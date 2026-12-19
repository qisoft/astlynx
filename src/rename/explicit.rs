//! One exact identifier substitution at caller-selected sites. No LSP or discovery.
use super::*;
use oxc_syntax::identifier::{is_identifier_name, is_identifier_part};
use serde::Deserialize;

pub const MAX_EDITS: usize = 512;
const MAX_FILES: usize = 64;
const MAX_FILE: usize = 2 * 1024 * 1024;
const MAX_TOTAL: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Site<'a> {
    file: &'a str,
    line: usize,
    column: usize,
    old: &'a str,
    new: &'a str,
}

fn name(s: &str) -> bool {
    s.len() <= 128 && is_identifier_name(s) && s.chars().all(identifier)
}

fn boundary(c: char) -> bool {
    identifier(c) || is_identifier_part(c)
}

fn document(before: String, sites: &mut [Site<'_>]) -> Result<Document> {
    // All coordinates refer to the unmodified snapshot. Advance only forward,
    // even for many length-changing substitutions on a single long line.
    sites.sort_unstable_by_key(|s| (s.line, s.column));
    let mut after = String::with_capacity(before.len());
    let mut ranges = Vec::with_capacity(sites.len());
    let (mut line, mut column, mut cursor) = (1, 1, 0);
    for site in sites {
        let start = cursor;
        while line < site.line || column < site.column {
            let c = before[cursor..]
                .chars()
                .next()
                .context("position past EOF")?;
            if c == '\n' {
                ensure!(line < site.line, "column past end of line");
                line += 1;
                column = 1;
            } else {
                column += c.len_utf16();
            }
            cursor += c.len_utf8();
        }
        ensure!(
            column == site.column,
            "overlap, duplicate or invalid UTF-16 column"
        );
        let rest = before[cursor..]
            .strip_prefix(site.old)
            .context("old identifier mismatch")?;
        ensure!(
            !before[..cursor].ends_with(boundary) && !rest.starts_with(boundary),
            "partial identifier edit refused"
        );
        after.push_str(&before[start..cursor]);
        after.push_str(site.new);
        let end = cursor + site.old.len();
        ranges.push((cursor, end));
        cursor = end;
        column += site.old.encode_utf16().count();
    }
    after.push_str(&before[cursor..]);
    ensure!(after.len() <= MAX_FILE, "edited file exceeds 2 MiB");
    Ok(Document {
        before,
        after,
        ranges,
    })
}

fn check_identifiers(language: &languages::Language, doc: &Document) -> Result<()> {
    let tree = language.tree(&doc.before)?;
    for &(start, end) in &doc.ranges {
        let node = tree
            .root_node()
            .descendant_for_byte_range(start, end)
            .context("missing syntax")?;
        ensure!(
            node.byte_range() == (start..end)
                && node.child_count() == 0
                && (node.kind() == "identifier"
                    || node.kind().ends_with("_identifier")
                    || node.kind() == "shorthand_property_identifier_pattern")
                && !doc.before[end..].starts_with("\\u"),
            "expected one complete identifier token"
        );
    }
    Ok(())
}

pub(super) fn prepare<'a>(
    root: &Path,
    home: &Path,
    modules: &[languages::Language],
    edits: &'a Value,
) -> Result<(Rename, &'a str)> {
    let list = edits.as_array().context("edits array required")?;
    ensure!(
        (1..=MAX_EDITS).contains(&list.len()),
        "expected 1 to {MAX_EDITS} edits"
    );
    ensure!(
        serde_json::to_vec(list)?.len() <= batch::MAX_INPUT,
        "edits exceed 128 KiB"
    );
    let (old, new) = (strv(&list[0], "old"), strv(&list[0], "new"));
    ensure!(
        name(old) && name(new) && old != new,
        "expected two different identifiers"
    );
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for item in list {
        ensure!(item.is_object(), "edit object required");
        let site = Site::deserialize(item)?;
        ensure!(
            site.old == old && site.new == new,
            "mixed identifier targets"
        );
        ensure!(
            site.line > 0 && site.column > 0,
            "expected positive line and column"
        );
        ensure!(
            site.file.len() <= 512
                && !site.file.contains(['\\', ':'])
                && !site.file.chars().any(char::is_control)
                && site
                    .file
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | "..")),
            "expected normalized project-relative file"
        );
        grouped.entry(site.file).or_default().push(site);
    }
    ensure!(grouped.len() <= MAX_FILES, "too many edit files");
    let home = home.canonicalize()?;
    let mut documents = BTreeMap::new();
    let mut remaining = MAX_TOTAL;
    for (file, mut sites) in grouped {
        let path = root.join(file);
        ensure!(!path.starts_with(&home), "unsafe data directory edit");
        let bytes = residuals::read(&path, MAX_FILE, remaining)?;
        ensure!(
            bytes.len() <= remaining && !bytes.contains(&0),
            "binary file or edit budget exceeded"
        );
        remaining -= bytes.len();
        let meta = path.metadata()?;
        ensure!(
            meta.mode() & 0o6000 == 0 && !meta.permissions().readonly(),
            "unsafe file mode"
        );
        let doc = document(String::from_utf8(bytes)?, &mut sites)
            .with_context(|| format!("invalid edit in {file}"))?;
        let language = languages::for_path(modules, file).context("unrecognized edit language")?;
        check_identifiers(language, &doc).with_context(|| format!("invalid edit in {file}"))?;
        documents.insert(path, doc);
    }
    Ok((
        Rename {
            original: old.to_owned(),
            documents,
        },
        new,
    ))
}

pub(crate) fn preview(
    tx: rusqlite::Transaction<'_>,
    home: &Path,
    root: &Path,
    status: &Value,
    q: &Value,
    modules: &[languages::Language],
) -> Result<Value> {
    ensure!(
        q.as_object().unwrap().keys().all(|k| matches!(
            k.as_str(),
            "op" | "root" | "edits" | "format" | "preview" | "hybrid"
        )) && q.get("preview").is_none_or(|v| v == true)
            && q.get("format").is_none_or(|v| v == "json" || v == "text"),
        "edit only previews explicit sites; use apply with the reviewed token"
    );
    let edits = &q["edits"];
    let (rename, new) = prepare(root, home, modules, edits)?;
    let hashes = indexed_hashes(&tx, root, &rename, false)?;
    tx.commit()?;
    let mut answer = json!({"edits": edits});
    report(root, home, modules, status, &rename, new, &mut answer);
    answer["review"] = review::describe(root, modules, &rename, &answer);
    let plan = json!({"root":root,"generation":status["generation"],"edits":edits,"hashes":hashes});
    if q["hybrid"] == true {
        answer["hybrid"] = json!(true);
        answer["outcome"] = json!("approval_required");
    }
    answer["token"] = json!(save_plan(home, root, plan, q, &rename.original, new)?);
    Ok(answer)
}
