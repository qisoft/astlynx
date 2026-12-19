use crate::*;
use anyhow::anyhow;
use std::{collections::BTreeMap, io::Write, os::unix::fs::MetadataExt};
use url::Url;

pub(crate) mod explicit;
pub(crate) mod hybrid;
mod residuals;
mod review;
pub(crate) mod typescript;
pub use review::render_rename_review;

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
fn documents(edit: &Value) -> Result<BTreeMap<&str, &Value>> {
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
    Ok(documents)
}

fn files(root: &Path, edit: &Value, new: &str) -> Result<Rename> {
    let mut result = BTreeMap::new();
    let mut original = None;
    for (uri, edits) in documents(edit)? {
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
/// Match every displayed replacement to the content-addressed plan before
/// handing out its approval token. Do not rely on counts from the provider.
pub fn validate_preview(home: &Path, root: &Path, reply: &Value) -> Result<()> {
    let token = strv(reply, "token");
    ensure!(
        token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid token"
    );
    let hybrid = reply["hybrid"] == true;
    let path = if hybrid {
        hybrid::slot(home, root)
    } else {
        home.join(token)
    };
    let bytes = fs::read(path)?;
    ensure!(token == hash(&bytes), "invalid preview plan");
    let plan: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        plan["root"] == json!(root) && plan.get("hybrid").is_some() == hybrid,
        "wrong preview root or workflow"
    );
    let (rename, new) = if let Some(edits) = reply.get("edits") {
        ensure!(
            hybrid && plan["edits"] == *edits && plan.get("edit").is_none(),
            "explicit preview differs from saved plan"
        );
        let modules = languages::Cache::default().snapshot(home, &[])?;
        explicit::prepare(root, home, &modules, edits)?
    } else {
        ensure!(
            plan["edit"] == reply["result"] && plan.get("edits").is_none(),
            "preview differs from saved plan"
        );
        let new = strv(&plan, "new");
        (files(root, &plan["edit"], new)?, new)
    };
    ensure!(
        reply["summary"]["old_name"] == rename.original
            && reply["summary"]["new_name"] == new
            && (!hybrid || plan["hybrid"] == json!([rename.original, new])),
        "wrong rename target"
    );
    for (file, doc) in &rename.documents {
        ensure!(
            plan["hashes"][file.to_str().context("path")?] == hash(doc.before.as_bytes()),
            "stale preview file"
        );
    }
    // No syntax trees are needed for coordinates.
    let locations = &review::describe(root, &[], &rename, reply)["locations"];
    ensure!(
        reply["review"]["locations"] == *locations,
        "wrong edit locations"
    );
    Ok(())
}

// Resolve on the same fresh index generation used to validate the LSP reply.
pub(super) fn resolve(graph: &graph::Graph<'_>, q: &Value) -> Result<Value> {
    ensure!(
        q.get("token").is_none() && q.get("apply").is_none(),
        "use apply with an approved token"
    );
    if q.get("name").is_none() {
        ensure!(
            q.get("preview").is_none()
                && q["line"].as_u64().is_some_and(|n| n > 0)
                && q["column"].as_u64().is_some_and(|n| n > 0),
            "expected name or file and positive line and column"
        );
        return Ok(q.clone());
    }
    ensure!(
        (q.get("handle").is_some() || (q.get("line").is_none() && q.get("column").is_none()))
            && (q.get("preview").is_none() || q["preview"] == true),
        "expected a symbol preview without coordinates"
    );
    ensure!(
        q.get("file").is_none() || !strv(q, "file").is_empty(),
        "expected a declaration file"
    );
    let name = strv(q, "name");
    ensure!(
        !name.is_empty() && name.chars().all(identifier),
        "expected an identifier"
    );
    ensure!(
        !strv(q, "new_name").is_empty() && q["new_name"] != name,
        "expected a different new_name"
    );
    // Only the daemon can supply coordinates alongside a validated handle.
    // The saved rank disambiguates definitions sharing one name and path.
    if q.get("handle").is_some() {
        ensure!(
            q["line"].as_u64().is_some_and(|n| n > 0)
                && q["column"].as_u64().is_some_and(|n| n > 0),
            "unresolved declaration handle"
        );
        return Ok(q.clone());
    }
    let mut request = q.clone();
    request["op"] = json!("definitions");
    let defs = graph.query(&request, 1)?;
    ensure!(
        defs["truncated"] == false,
        "ambiguous definition for {name}; narrow with --from or use file, line and column"
    );
    let site = &defs["items"][0];
    let file = site["path"]
        .as_str()
        .with_context(|| format!("no indexed definition for {name}"))?;
    let path = Path::new(graph.root).join(file);
    ensure!(
        path.canonicalize()? == path && path.metadata()?.nlink() == 1,
        "unsafe definition path"
    );
    let text = fs::read_to_string(path)?;
    let row = site["line"].as_u64().context("missing definition line")? as usize;
    let byte = site["column"]
        .as_u64()
        .context("missing definition column")? as usize
        - 1;
    let line = text
        .split('\n')
        .nth(row - 1)
        .context("definition line changed")?;
    let prefix = line.get(..byte).context("invalid definition column")?;
    ensure!(
        line[byte..]
            .strip_prefix(name)
            .is_some_and(|rest| !rest.starts_with(identifier))
            && !prefix.ends_with(identifier),
        "definition changed or truncated"
    );
    request["op"] = json!("rename");
    request["file"] = json!(file);
    request["line"] = json!(row);
    request["column"] = json!(prefix.encode_utf16().count() + 1);
    Ok(request)
}

pub(super) fn preview(
    tx: rusqlite::Transaction<'_>,
    home: &Path,
    root: &Path,
    snapshot: (&Value, Arc<bindings::Paths>),
    request: &Value,
    modules: &[languages::Language],
    answer: &mut Value,
) -> Result<()> {
    let (status, paths) = snapshot;
    let new = strv(request, "new_name");
    let generation = &status["generation"];
    let rename = files(root, &answer["result"], new)?;
    if let Some(first) = answer
        .as_object_mut()
        .and_then(|a| a.remove("initial_typescript_edit"))
    {
        let graph = graph::Graph {
            row_time: Default::default(),
            modules,
            paths,
            c: &tx,
            root: root.to_str().context("non UTF-8 root")?,
            config: Value::Null,
        };
        typescript::validate(&graph, &rename, &first, new)?;
    }
    if let Some(name) = request.get("name") {
        let path = root.join(strv(request, "file"));
        let doc = rename
            .documents
            .get(&path)
            .context("rename omitted the definition file")?;
        let pos = json!({
            "line":request["line"].as_u64().context("missing definition line")? - 1,
            "character":request["column"].as_u64().context("missing definition column")? - 1
        });
        let start = offset(&doc.before, &pos)?;
        ensure!(
            *name == rename.original
                && doc
                    .ranges
                    .binary_search(&(start, start + rename.original.len()))
                    .is_ok(),
            "rename did not include the selected definition or saved declaration"
        );
        answer["definition"] =
            json!({"path":request["file"], "line":request["line"], "column":request["column"]});
    } else if request["format"] == "agent" {
        answer["position"] =
            json!({"path":request["file"], "line":request["line"], "column":request["column"]});
    }
    let hashes = indexed_hashes(&tx, root, &rename, request.get("name").is_some())?;
    // The advisory walk needs no database lock. Apply rechecks the generation.
    tx.commit()?;
    report(root, home, modules, status, &rename, new, answer);
    answer["review"] = review::describe(root, modules, &rename, answer);
    let plan = json!({"root":root,"generation":generation,"new":new,"edit":answer["result"],"hashes":hashes});
    // The local client validates the full edit against the saved plan before
    // rendering a compact preview. Only the renderer may omit the raw edit.
    answer["token"] = json!(save_plan(home, root, plan, request, &rename.original, new)?);
    Ok(())
}

fn indexed_hashes<'a>(
    tx: &rusqlite::Transaction<'_>,
    root: &Path,
    rename: &'a Rename,
    check_boundaries: bool,
) -> Result<BTreeMap<&'a PathBuf, String>> {
    let mut hashes = BTreeMap::new();
    for (path, doc) in &rename.documents {
        if check_boundaries {
            ensure!(
                doc.ranges
                    .iter()
                    .all(|&(a, b)| !doc.before[..a].ends_with(identifier)
                        && !doc.before[b..].starts_with(identifier)),
                "partial identifier edit refused"
            );
        }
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
    Ok(hashes)
}

fn plan_path(home: &Path, root: &Path, token: &str) -> Result<PathBuf> {
    let path = home.join(token);
    Ok(if path.try_exists()? {
        path
    } else {
        hybrid::slot(home, root)
    })
}

fn save_plan(
    home: &Path,
    root: &Path,
    mut plan: Value,
    q: &Value,
    old: &str,
    new: &str,
) -> Result<String> {
    let mut tmp = tempfile::Builder::new().rand_bytes(24).tempfile_in(home)?;
    let hybrid = q["hybrid"] == true;
    if hybrid {
        // Repeating even an identical preview requires a fresh approval.
        plan["hybrid"] = json!([old, new]);
        plan["nonce"] = json!(tmp.path().file_name().unwrap().to_str().unwrap());
    }
    let bytes = serde_json::to_vec(&plan)?;
    let token = hash(&bytes);
    tmp.write_all(&bytes)?;
    tmp.persist(if hybrid {
        hybrid::slot(home, root)
    } else {
        home.join(&token)
    })?;
    Ok(token)
}
pub(super) fn apply(
    tx: rusqlite::Transaction<'_>,
    home: &Path,
    root: &Path,
    status: &Value,
    q: &Value,
    modules: &[languages::Language],
) -> Result<Value> {
    ensure!(
        q.as_object()
            .unwrap()
            .keys()
            .all(|k| matches!(k.as_str(), "op" | "root" | "token" | "format")),
        "apply accepts only an approved token"
    );
    let generation = &status["generation"];
    let token = strv(q, "token");
    ensure!(
        token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid token"
    );
    let path = plan_path(home, root, token)?;
    let in_slot = path != home.join(token);
    let _guard = if in_slot {
        Some(hybrid::lock(&path)?)
    } else {
        None
    };
    let data = fs::read(&path)?;
    ensure!(hash(&data) == token, "invalid plan");
    let plan: Value = serde_json::from_slice(&data)?;
    ensure!(
        plan.get("hybrid").is_some() == in_slot
            && plan["root"] == json!(root)
            && &plan["generation"] == generation,
        "stale preview or wrong root"
    );
    let (rename, new) = if let Some(edits) = plan.get("edits") {
        explicit::prepare(root, home, modules, edits)?
    } else {
        let new = strv(&plan, "new");
        (files(root, &plan["edit"], new)?, new)
    };
    let docs = &rename.documents;
    for (file, doc) in docs {
        ensure!(
            plan["hashes"][file.to_str().context("path")?] == hash(doc.before.as_bytes()),
            "stale file"
        );
    }
    let mut staged = vec![];
    for (file, Document { before, after, .. }) in docs {
        let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap())?;
        tmp.write_all(after.as_bytes())?;
        tmp.as_file()
            .set_permissions(file.metadata()?.permissions())?;
        staged.push((tmp, file, before));
    }
    for (_, file, before) in &staged {
        ensure!(
            residuals::read(file, before.len(), before.len())? == before.as_bytes(),
            "concurrent modification"
        )
    }
    for (tmp, file, before) in staged {
        // Other targets may have changed since the all-files preflight.
        ensure!(
            residuals::read(file, before.len(), before.len())? == before.as_bytes(),
            "concurrent modification during apply, inspect previously written files"
        );
        tmp.persist(file)?;
    }
    fs::remove_file(path)?;
    tx.commit()?;
    let mut answer =
        json!({"changed":docs.keys().collect::<Vec<_>>(), "verification":verify(root, &rename)});
    answer["verification"]["plan_id"] = json!(hash(token.as_bytes()));
    report(root, home, modules, status, &rename, new, &mut answer);
    if q["format"] == "agent" {
        for (path, doc) in docs {
            let file = path.strip_prefix(root).unwrap().to_str().unwrap();
            let sites: Vec<_> = review::coordinates(doc)
                .map(|(line, column)| format!("{line}:{column}"))
                .collect();
            answer["review"]["locations"][file] = json!(sites);
        }
    }
    Ok(answer)
}

fn verify(root: &Path, rename: &Rename) -> Value {
    let mut failed = vec![];
    for (path, doc) in &rename.documents {
        let actual = residuals::read(path, usize::MAX, doc.after.len());
        let reason = match actual {
            Ok(bytes) if bytes == doc.after.as_bytes() => continue,
            Ok(_) => "contents differ",
            Err(_) => "unsafe or unreadable file",
        };
        failed.push(json!({"path":path.strip_prefix(root).unwrap(),"reason":reason}));
    }
    json!({"matches_plan":failed.is_empty(),"failed":failed,"basis":"Re-read changed files and compared bytes with the approved edit."})
}

const SEMANTICS: &str = "Semantic coverage is unknown. Review remaining matches manually.";
const INDEX_SKIPS: &str = "The index skipped files.";
const SCAN_LIMITS: &str = "Residual scan truncated or skipped files.";

fn report(
    root: &Path,
    home: &Path,
    modules: &[languages::Language],
    status: &Value,
    rename: &Rename,
    new: &str,
    answer: &mut Value,
) {
    let applied = answer.get("verification").is_some();
    let residuals = residuals::scan(root, home, modules, rename, applied);
    let mut warnings = vec![SEMANTICS];
    if applied && answer["verification"]["matches_plan"] != true {
        warnings.push("Verification failed after writing. Inspect the diff immediately.");
    }
    if status["skipped"] != json!([]) {
        answer["skipped"] = status["skipped"].clone();
        warnings.push(INDEX_SKIPS);
    }
    if residuals["truncated"] == true || residuals["skipped"] != 0 {
        warnings.push(SCAN_LIMITS);
    }
    let files: Vec<_> = rename
        .documents
        .iter()
        .map(|(p, d)| json!({"path":p.strip_prefix(root).unwrap(),"edits":d.ranges.len()}))
        .collect();
    let edits: usize = rename.documents.values().map(|d| d.ranges.len()).sum();
    answer["summary"] =
        json!({"old_name":rename.original,"new_name":new,"edits":edits,"files":files});
    answer["residuals"] = residuals;
    answer["warnings"] = json!(warnings);
}

pub fn render(answer: &Value) -> String {
    use std::fmt::Write;
    let summary = &answer["summary"];
    let Some(files) = summary["files"].as_array() else {
        return answer.to_string();
    };
    let mut out = format!(
        "{} → {} · {} edits in {} files",
        strv(summary, "old_name").escape_debug(),
        strv(summary, "new_name").escape_debug(),
        summary["edits"],
        files.len()
    );
    if let Some(site) = answer.get("definition") {
        let _ = write!(
            out,
            "\nDefinition {}:{}:{}",
            site["path"], site["line"], site["column"]
        );
    }
    if let Some(site) = answer.get("position") {
        let _ = write!(
            out,
            "\nPosition {}:{}:{}",
            site["path"], site["line"], site["column"]
        );
    }
    let checked = answer["review"]["checks"]["saved_plan"] == true;
    if let Some(review) = answer.get("review") {
        let _ = write!(out, "\nEdit hints {}", review["categories"]);
        if !checked {
            let _ = write!(
                out,
                " · unresolved references unknown\nCollected residuals {}",
                review["residual_counts"]
            );
        }
    }
    for file in files {
        let _ = write!(out, "\n  {} · {}", file["path"], file["edits"]);
        if let Some(sites) = answer["review"]["locations"][strv(file, "path")].as_array() {
            for site in sites.iter().filter_map(Value::as_str) {
                let _ = write!(out, " {site}");
            }
        }
    }
    if let Some(check) = answer.get("verification") {
        let _ = write!(
            out,
            "\nWritten files match approved edits: {}",
            check["matches_plan"]
        );
        if check["matches_plan"] != true {
            let _ = write!(out, " {}", check["failed"]);
        }
    }
    if checked {
        out.push_str(&render_rename_review(answer));
    } else {
        let hits = answer["residuals"]["hits"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let _ = write!(
            out,
            "\nRemaining candidates shown: {} of {} collected",
            hits.len().min(10),
            hits.len()
        );
        for hit in hits.iter().take(10) {
            let _ = write!(
                out,
                "\n  {}:{}:{} {}",
                hit["path"],
                hit["line"],
                hit["column"],
                strv(hit, "context")
            );
        }
        for warning in answer["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let _ = write!(out, "\nWarning: {warning}");
        }
    }
    if let Some(token) = answer["token"].as_str() {
        let _ = write!(
            out,
            "\nReview all replacement sites above (1-based line:UTF-16 column) and warnings.\nOnly after approval, run astlynx apply ROOT TOKEN or use MCP op apply with the same root and token. Apply verifies all written files.\nToken: {token}"
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_reports_divergence_without_repairing_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("source.txt");
        let rename = Rename {
            original: "old".into(),
            documents: BTreeMap::from([(
                path.clone(),
                Document {
                    before: "old".into(),
                    after: "new".into(),
                    ranges: vec![(0, 3)],
                },
            )]),
        };
        fs::write(&path, "old again").unwrap();
        let check = verify(&root, &rename);
        assert_eq!(check["matches_plan"], false);
        assert_eq!(check["failed"][0]["path"], "source.txt");
        let scan = residuals::scan(&root, &root.join("state"), &[], &rename, true);
        assert_eq!(scan["hits"][0]["column"], 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "old again");
        fs::remove_file(&path).unwrap();
        assert_eq!(verify(&root, &rename)["matches_plan"], false);
    }
}
