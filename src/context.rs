//! Optional source windows from the same indexed generation as the query.
//! Keep snippets out of memoized effects and shared parser facts.
use crate::{hash, strv};
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path},
};

pub const MAX_LINES: u64 = 10;
const FILE_BYTES: u64 = 2 << 20;
const READ_BYTES: u64 = 8 << 20;
const MAX_FILES: usize = 64;
const WINDOW_BYTES: usize = 4096;
const RESPONSE_BYTES: usize = 64 << 10;

pub fn extend_schema(fields: &mut Value) {
    fields["context"] = json!({"type":"integer","minimum":0,"maximum":MAX_LINES,
        "description":"Project source lines around each callers, references, impact, effects or expand match. Zero includes only the matching line. Symbol queries only."});
}

pub fn parse(q: &Value) -> Result<Option<usize>> {
    let Some(value) = q.get("context") else {
        return Ok((q["op"] == "expand").then_some(2));
    };
    ensure!(
        matches!(
            strv(q, "op"),
            "callers" | "references" | "impact" | "effects" | "expand"
        ) && q["changed"] != true,
        "context requires callers, references, impact, effects or expand without --changed"
    );
    let radius = value.as_u64().filter(|n| *n <= MAX_LINES);
    ensure!(
        radius.is_some(),
        "context must be an integer in 0..{MAX_LINES}"
    );
    Ok(radius.map(|n| n as usize))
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
    if slice.iter().map(|s| s.len()).sum::<usize>() > WINDOW_BYTES {
        return Err("window too large");
    }
    let value = json!({"start_line":first+1,"lines":slice});
    let size = value.to_string().len();
    *remaining = remaining.checked_sub(size).ok_or("response limit")?;
    Ok(value)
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

pub(crate) fn attach(c: &Connection, root: &str, result: &mut Value, radius: usize) -> Result<()> {
    let key = if result.get("items").is_some() {
        "items"
    } else {
        "effects"
    };
    let mut files = BTreeMap::<String, Vec<&mut Value>>::new();
    for row in result[key].as_array_mut().unwrap() {
        let path = strv(site(row), "path");
        if path.is_empty() || site(row).get("package").is_some() {
            row["context"] = json!({"unavailable":"no project site"});
        } else {
            files.entry(path.to_owned()).or_default().push(row);
        }
    }

    let mut lookup = c.prepare_cached("SELECT blob FROM files WHERE root=? AND path=?")?;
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
        let lines = source
            .as_deref()
            .map_err(|e| *e)
            .map(|s| s.lines().collect::<Vec<_>>());
        for row in rows {
            let line = match_line(row);
            row["context"] = match &lines {
                Ok(lines) => window(lines, line, radius, &mut output_left),
                Err(reason) => Err(*reason),
            }
            .unwrap_or_else(|reason| json!({"unavailable":reason}));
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
