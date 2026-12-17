use crate::*;
use anyhow::anyhow;
use std::{collections::BTreeMap, io::Write, os::unix::fs::MetadataExt};
use url::Url;

mod residuals;

struct Document {
    before: String,
    after: String,
    ranges: Vec<(usize, usize)>,
}

struct Rename {
    original: String,
    documents: BTreeMap<PathBuf, Document>,
}

fn identifier(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

fn offset(s: &str, pos: &Value) -> Result<usize> {
    let line = pos["line"].as_u64().context("missing line")? as usize;
    let col = pos["character"].as_u64().context("missing column")? as usize;
    let start = s
        .split_inclusive('\n')
        .take(line)
        .map(str::len)
        .sum::<usize>();
    ensure!(s[..start].matches('\n').count() == line, "invalid line");
    let mut units = 0;
    for (i, c) in s[start..].char_indices() {
        if units == col {
            return Ok(start + i);
        }
        ensure!(c != '\n', "invalid column");
        units += c.len_utf16();
    }
    ensure!(units == col, "invalid offset");
    Ok(s.len())
}
fn files(root: &Path, edit: &Value, new: &str) -> Result<Rename> {
    let mut documents = BTreeMap::new();
    if let Some(map) = edit["changes"].as_object() {
        for (uri, changes) in map {
            documents.insert(uri.as_str(), changes);
        }
    }
    if let Some(list) = edit["documentChanges"].as_array() {
        for doc in list {
            let uri = doc["textDocument"]["uri"]
                .as_str()
                .context("resource operations refused")?;
            ensure!(
                documents.insert(uri, &doc["edits"]).is_none(),
                "duplicate document"
            );
        }
    }
    let mut result = BTreeMap::new();
    let mut original = None;
    for (uri, edits) in documents {
        let path = Url::parse(uri)?
            .to_file_path()
            .map_err(|_| anyhow!("expected local URI"))?;
        ensure!(
            path.starts_with(root) && path.canonicalize()? == path && path.metadata()?.nlink() == 1,
            "unsafe edit path"
        );
        let before = fs::read_to_string(&path)?;
        let mut after = before.clone();
        let mut ranges = vec![];
        for edit in edits.as_array().context("invalid edits")? {
            ensure!(edit["newText"] == new, "non-identifier edit refused");
            let a = offset(&before, &edit["range"]["start"])?;
            let b = offset(&before, &edit["range"]["end"])?;
            ensure!(a < b, "empty or invalid range");
            let old = &before[a..b];
            ensure!(old.chars().all(identifier), "non-identifier range");
            ensure!(
                original.get_or_insert_with(|| old.to_owned()) == old,
                "inconsistent identifiers"
            );
            ranges.push((a, b));
        }
        ranges.sort();
        let mut end = before.len();
        for &(a, b) in ranges.iter().rev() {
            ensure!(b <= end, "overlapping edits");
            after.replace_range(a..b, new);
            end = a
        }
        ensure!(before != after, "no changes");
        let document = Document {
            before,
            after,
            ranges,
        };
        ensure!(result.insert(path, document).is_none(), "duplicate file");
    }
    Ok(Rename {
        original: original.context("no rename edits")?,
        documents: result,
    })
}
pub fn preview(
    tx: rusqlite::Transaction<'_>,
    home: &Path,
    root: &Path,
    generation: &Value,
    q: &Value,
    modules: &[languages::Language],
    answer: &mut Value,
) -> Result<()> {
    let new = strv(q, "new_name");
    let rename = files(root, &answer["result"], new)?;
    if q.get("handle").is_some() {
        let doc = rename
            .documents
            .get(&root.join(strv(q, "file")))
            .context("rename omitted saved declaration")?;
        let pos = json!({"line": q["line"].as_u64().context("missing line")? - 1,
            "character": q["column"].as_u64().context("missing column")? - 1});
        let start = offset(&doc.before, &pos)?;
        ensure!(
            rename.original == q["name"]
                && doc.ranges.contains(&(start, start + rename.original.len())),
            "rename did not edit the saved declaration"
        );
    }
    let mut hashes = BTreeMap::new();
    for (path, doc) in &rename.documents {
        let id: String = tx
            .query_row(
                "SELECT blob FROM files WHERE root=? AND path=?",
                rusqlite::params![root.to_str(), path.strip_prefix(root)?.to_str()],
                |r| r.get(0),
            )
            .context("edit outside indexed files")?;
        let digest = hash(doc.before.as_bytes());
        ensure!(
            id.ends_with(&digest),
            "document changed while preparing edits"
        );
        hashes.insert(path, digest);
    }
    // The advisory walk needs no database lock. Apply rechecks the generation.
    tx.commit()?;
    answer["residuals"] = residuals::scan(root, home, modules, &rename);
    let plan = json!({"root":root,"generation":generation,"new":new,"edit":answer["result"],"hashes":hashes});
    let bytes = serde_json::to_vec(&plan)?;
    let token = hash(&bytes);
    fs::write(home.join(&token), bytes)?;
    answer["token"] = json!(token);
    Ok(())
}
pub fn apply(home: &Path, root: &Path, generation: &Value, token: &str) -> Result<Value> {
    ensure!(
        token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid token"
    );
    let path = home.join(token);
    let data = fs::read(&path)?;
    ensure!(hash(&data) == token, "invalid plan");
    let plan: Value = serde_json::from_slice(&data)?;
    ensure!(
        plan["root"] == json!(root) && &plan["generation"] == generation,
        "stale preview or wrong root"
    );
    let docs = files(root, &plan["edit"], strv(&plan, "new"))?.documents;
    let mut staged = vec![];
    for (file, Document { before, after, .. }) in &docs {
        ensure!(
            plan["hashes"][file.to_str().context("path")?] == hash(before.as_bytes()),
            "stale file"
        );
        let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap())?;
        tmp.write_all(after.as_bytes())?;
        tmp.as_file()
            .set_permissions(file.metadata()?.permissions())?;
        staged.push((tmp, file, before));
    }
    for (_, file, before) in &staged {
        ensure!(
            fs::read_to_string(file)? == **before,
            "concurrent modification"
        )
    }
    for (tmp, file, _) in staged {
        tmp.persist(file)?;
    }
    fs::remove_file(path)?;
    Ok(json!({"changed":docs.keys().collect::<Vec<_>>()}))
}
