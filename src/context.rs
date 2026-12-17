//! Optional source windows from the same indexed generation as the query.
//! Keep snippets out of memoized effects and shared parser facts.
use crate::{graph::Graph, hash, strv};
use anyhow::{ensure, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path},
};

mod auto;
pub use auto::Shared;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Radius(usize),
    Auto,
}

pub const MAX_LINES: u64 = 10;
const FILE_BYTES: u64 = 2 << 20;
const READ_BYTES: u64 = 8 << 20;
const MAX_FILES: usize = 64;
const WINDOW_BYTES: usize = 4096;
const RESPONSE_BYTES: usize = 64 << 10;

pub fn extend_schema(fields: &mut Value) {
    fields["context"] = json!({"oneOf":[
        {"type":"integer","minimum":0,"maximum":MAX_LINES},
        {"type":"string","const":"auto"}],
        "description":"Source context for callers, references, impact, effects or expand symbol queries. Zero includes the matching line. Auto selects bounded expressions and alias imports, sharing repeated windows."});
}

pub fn parse(q: &Value) -> Result<Option<Mode>> {
    let Some(value) = q.get("context") else {
        return Ok((q["op"] == "expand").then_some(Mode::Radius(2)));
    };
    ensure!(
        matches!(
            strv(q, "op"),
            "callers" | "references" | "impact" | "effects" | "expand"
        ) && q["changed"] != true,
        "context requires callers, references, impact, effects or expand without --changed"
    );
    if value == "auto" {
        return Ok(Some(Mode::Auto));
    }
    let radius = value.as_u64().filter(|n| *n <= MAX_LINES);
    ensure!(
        radius.is_some(),
        "context must be auto or an integer in 0..{MAX_LINES}"
    );
    Ok(radius.map(|n| Mode::Radius(n as usize)))
}

type SourceResult<T> = std::result::Result<T, &'static str>;

pub(crate) fn read(
    root: &Path,
    path: &str,
    blob: &str,
    remaining: &mut u64,
) -> SourceResult<String> {
    if path.is_empty()
        || !Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("unsafe path");
    }
    let file = root.join(path);
    if file.canonicalize().map_err(|_| "missing source")? != file {
        return Err("unsafe path");
    }
    let mut handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
        .map_err(|_| "unreadable source")?;
    let meta = handle.metadata().map_err(|_| "unreadable source")?;
    if !meta.is_file() || meta.len() > FILE_BYTES {
        return Err("unsupported source");
    }
    if meta.len() > *remaining {
        return Err("read limit");
    }
    *remaining -= meta.len();
    let mut bytes = vec![0; meta.len() as usize];
    handle
        .read_exact(&mut bytes)
        .map_err(|_| "unreadable source")?;
    if handle.metadata().map_err(|_| "unreadable source")?.len() != meta.len()
        || blob.rsplit(':').next() != Some(&hash(&bytes))
    {
        return Err("stale source");
    }
    String::from_utf8(bytes).map_err(|_| "invalid source")
}

fn window(
    lines: &[&str],
    line: usize,
    radius: usize,
    remaining: &mut usize,
) -> SourceResult<Value> {
    if line == 0 || line > lines.len() {
        return Err("missing line");
    }
    let first = (line - 1).saturating_sub(radius);
    let slice = &lines[first..(line + radius).min(lines.len())];
    let value = excerpt(first, slice)?;
    charge(&value, 0, remaining)?;
    Ok(value)
}

fn excerpt(first: usize, slice: &[&str]) -> SourceResult<Value> {
    if slice.iter().map(|s| s.len()).sum::<usize>() > WINDOW_BYTES {
        return Err("window too large");
    }
    Ok(json!({"start_line":first+1,"lines":slice}))
}

fn charge(value: &Value, overhead: usize, remaining: &mut usize) -> SourceResult<()> {
    let size = value.to_string().len() + overhead;
    *remaining = remaining.checked_sub(size).ok_or("response limit")?;
    Ok(())
}

fn site(row: &Value) -> &Value {
    row.get("site")
        .or_else(|| row["chain"].as_array()?.last())
        .unwrap_or(row)
}

// Call facts point at the receiver. Keep their original coordinates,
// but center the window on the final line of a multiline callee.
fn match_line(row: &Value) -> usize {
    let site = site(row);
    let line = site["line"].as_u64().unwrap_or(0) as usize;
    let expression = site["via"].as_str().unwrap_or_else(|| strv(site, "detail"));
    line + expression.matches('\n').count()
}

pub(crate) fn attach(graph: &Graph<'_>, result: &mut Value, mode: Mode) -> Result<()> {
    let root = graph.root;
    let key = if result.get("items").is_some() {
        "items"
    } else {
        "effects"
    };
    let items = result[key].as_array_mut().unwrap();
    // Reference rows lack the binding labels attached to call edges.
    let ambiguous_refs = mode == Mode::Auto
        && key == "items"
        && items.first().is_some_and(|row| row.get("match").is_none())
        && graph
            .rows("definitions", strv(&items[0], "name"), None, 2)?
            .len()
            > 1;
    let mut files = BTreeMap::<String, Vec<&mut Value>>::new();
    for row in items {
        let path = strv(site(row), "path");
        if path.is_empty() || site(row).get("package").is_some() {
            row["context"] = json!({"unavailable":"no project site"});
        } else {
            files.entry(path.to_owned()).or_default().push(row);
        }
    }

    let mut lookup = graph
        .c
        .prepare_cached("SELECT blob FROM files WHERE root=? AND path=?")?;
    let mut read_left = READ_BYTES;
    let mut output_left = RESPONSE_BYTES;
    for (index, (path, rows)) in files.into_iter().enumerate() {
        let source = if index >= MAX_FILES || output_left == 0 {
            Err("context limit")
        } else {
            lookup
                .query_row([root, &path], |row| row.get::<_, String>(0))
                .optional()?
                .ok_or("not indexed")
                .and_then(|id| read(Path::new(root), &path, &id, &mut read_left))
        };
        let source = match source {
            Ok(source) => source,
            Err(reason) => {
                for row in rows {
                    row["context"] = json!({"unavailable":reason});
                }
                continue;
            }
        };
        let lines: Vec<_> = source.lines().collect();
        match mode {
            Mode::Radius(radius) => {
                for row in rows {
                    row["context"] = window(&lines, match_line(row), radius, &mut output_left)
                        .unwrap_or_else(|reason| json!({"unavailable":reason}));
                }
            }
            Mode::Auto => auto::attach(
                graph,
                &path,
                &source,
                &lines,
                rows,
                ambiguous_refs,
                &mut output_left,
            )?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn only_return_current_regular_indexed_sources_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&root).unwrap();
        let file = root.join("a.ts");
        let blob = format!("5:module:{}", hash(b"original"));
        let load = |path| read(&root, path, &blob, &mut { READ_BYTES });
        assert_eq!(load("a.ts"), Err("missing source"));
        fs::write(&file, b"original").unwrap();
        assert_eq!(load("a.ts").unwrap(), "original");
        assert_eq!(read(&root, "a.ts", &blob, &mut 2), Err("read limit"));
        assert_eq!(load(file.to_str().unwrap()), Err("unsafe path"));
        assert_eq!(load("../a.ts"), Err("unsafe path"));
        symlink(&file, root.join("link.ts")).unwrap();
        assert_eq!(load("link.ts"), Err("unsafe path"));
        symlink(dir.path(), root.join("outside")).unwrap();
        fs::write(dir.path().join("secret.ts"), b"original").unwrap();
        assert_eq!(load("outside/secret.ts"), Err("unsafe path"));
        fs::write(&file, b"modified").unwrap();
        assert_eq!(load("a.ts"), Err("stale source"));
        fs::File::create(&file)
            .unwrap()
            .set_len(FILE_BYTES + 1)
            .unwrap();
        assert_eq!(load("a.ts"), Err("unsupported source"));
    }

    #[test]
    fn oversized_or_missing_windows_do_not_consume_the_response_allowance() {
        let lines = ["tiny", &"x".repeat(WINDOW_BYTES)];
        let mut left = 64;
        assert_eq!(window(&lines, 0, 0, &mut left), Err("missing line"));
        assert_eq!(window(&lines, 3, 0, &mut left), Err("missing line"));
        assert_eq!(window(&lines, 1, 1, &mut left), Err("window too large"));
        assert_eq!(window(&lines, 2, 0, &mut left), Err("response limit"));
        assert_eq!(left, 64);
        assert!(window(&lines, 1, 0, &mut left).is_ok());
        assert!(left < 64);
    }
}
