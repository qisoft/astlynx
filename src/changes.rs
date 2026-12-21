//! Compare Git blobs with indexed files. The base graph lives only in a savepoint.
use crate::{graph::Graph, languages::Language, *};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};

const BASE: &str = ":git-base";
const MAX_FILES: usize = 256;
const MAX_SIZE: usize = 2 * 1024 * 1024;
const MAX_DEFS: usize = 4096;

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["--no-replace-objects", "-c", "core.fsmonitor=false"])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "Git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

pub fn resolve(root: &Path, q: &Value) -> Result<String> {
    let base = q
        .get("base")
        .map_or(Some("HEAD"), Value::as_str)
        .context("expected a Git revision")?;
    ensure!(
        !base.is_empty()
            && base.len() <= 512
            && !base.starts_with('-')
            && base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._/-~^".contains(&b)),
        "invalid Git base"
    );
    let oid = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    let oid = std::str::from_utf8(&oid)?.trim();
    ensure!(
        oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a SHA-1 Git commit"
    );
    Ok(oid.into())
}

type Tree = BTreeMap<String, String>;

fn tree(root: &Path, modules: &[Language], commit: &str) -> Result<(Tree, Tree)> {
    let data = git(root, &["ls-tree", "-rzl", commit, "--", "."])?;
    let mut files = Tree::new();
    let mut configs = Tree::new();
    for entry in std::str::from_utf8(&data)?.split_terminator('\0') {
        let (header, path) = entry.split_once('\t').context("invalid Git tree")?;
        if !header.starts_with("100") || path.split('/').any(|p| index::IGNORED.contains(&p)) {
            continue;
        }
        let mut fields = header.split_whitespace();
        let oid = fields.nth(2).context("missing Git object")?;
        let size: usize = fields.next().context("missing Git blob size")?.parse()?;
        // A relative extends may refer to a JSON file with an arbitrary name.
        if path.ends_with(".json") || path == "pnpm-workspace.yaml" {
            configs.insert(
                path.into(),
                if size <= MAX_SIZE {
                    oid.into()
                } else {
                    String::new()
                },
            );
        }
        if languages::for_path(modules, path).is_some_and(Language::parses) {
            files.insert(
                path.into(),
                if size > MAX_SIZE {
                    String::new()
                } else {
                    oid.into()
                },
            );
        }
    }
    Ok((files, configs))
}

fn config(mut read: impl FnMut(&str) -> Result<Option<Vec<u8>>>) -> Result<Value> {
    for path in [".astlynx.json", ".semledger.json"] {
        if let Some(bytes) = read(path)? {
            return Ok(serde_json::from_slice(&bytes)?);
        }
    }
    Ok(json!({}))
}

#[derive(Default)]
struct Report {
    files: Vec<Value>,
    symbols: Vec<Value>,
    callers: Vec<Value>,
    tests: BTreeSet<(String, String)>,
    unknown: BTreeSet<String>,
    truncated: bool,
    limit: usize,
}

pub(crate) fn test_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let stem = Path::new(&path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    path.split('/')
        .any(|s| matches!(s, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || ["test", "tests", "spec"].iter().any(|tag| {
            stem == *tag
                || stem.starts_with(&format!("{tag}_"))
                || stem.ends_with(&format!("_{tag}"))
                || stem.ends_with(&format!(".{tag}"))
        })
        || stem.ends_with("tests")
}

// Keep owner names, but discard coordinates so inserting a line above a
// declaration does not make every subsequent symbol look modified.
type Definitions = BTreeMap<(String, String, usize), (Value, String)>;
fn definitions(
    graph: &Graph,
    path: &str,
    source: &str,
    report: &mut Report,
) -> Result<Definitions> {
    let lang = languages::for_path(graph.modules, path).context("missing language")?;
    let tree = lang.tree(source)?;
    let mut defs = Definitions::new();
    let mut counts = BTreeMap::new();
    let mut module = blake3::Hasher::new();
    for kind in [
        "diagnostics",
        "coverage",
        "imports",
        "effect",
        "model",
        "calls",
        "imported",
        "parameter_call",
        "definitions",
    ] {
        let rows = graph.rows(
            kind,
            "",
            Some((
                path,
                if matches!(kind, "diagnostics" | "coverage" | "definitions") {
                    ""
                } else {
                    "<module>"
                },
            )),
            MAX_DEFS + 1,
        )?;
        if rows.len() > MAX_DEFS {
            report.truncated = true;
        }
        for row in rows.into_iter().take(MAX_DEFS) {
            if matches!(kind, "diagnostics" | "coverage") {
                report.unknown.insert(format!("{path}: partial extraction"));
                break;
            }
            if kind != "definitions" {
                module.update(format!("{kind}:{}:{}\n", row["name"], row["detail"]).as_bytes());
                continue;
            }
            let point = tree_sitter::Point::new(
                (row["line"].as_u64().unwrap() as usize).saturating_sub(1),
                (row["column"].as_u64().unwrap() as usize).saturating_sub(1),
            );
            let mut node = tree
                .root_node()
                .named_descendant_for_point_range(point, point);
            while node.is_some_and(|n| {
                !lang
                    .package
                    .syntax
                    .definitions
                    .iter()
                    .any(|k| k == n.kind())
            }) {
                node = node.unwrap().parent();
            }
            let fingerprint = if let Some(n) = node {
                hash(&source.as_bytes()[n.byte_range()])
            } else {
                report
                    .unknown
                    .insert(format!("{path}: missing declaration span"));
                hash(source.as_bytes())
            };
            let name = strv(&row, "name").to_owned();
            let owner = strv(&row, "owner").split('@').next().unwrap().to_owned();
            let index = counts.entry((name.clone(), owner.clone())).or_insert(0);
            *index += 1;
            if *index > 1 {
                report.unknown.insert(format!("{path}: ambiguous {name}"));
            }
            defs.insert((name, owner, *index), (row, fingerprint));
        }
    }
    if module.count() > 0 {
        defs.insert(
            ("<module>".into(), "".into(), 0),
            (
                json!({"path":path,"name":"<module>","line":1}),
                module.finalize().to_string(),
            ),
        );
    }
    Ok(defs)
}

#[derive(Default)]
struct Facts {
    calls: Vec<String>,
    effects: Vec<String>,
    incomplete: bool,
}

fn facts(graph: &Graph, def: Option<&Value>, report: &mut Report) -> Result<Facts> {
    let Some(def) = def else {
        return Ok(Facts::default());
    };
    let path = strv(def, "path");
    let name = strv(def, "name");
    let owner = if name == "<module>" {
        name.to_string()
    } else {
        graph::key(def)
    };
    let mut out = Facts::default();
    for kind in ["calls", "imported", "parameter_call"] {
        let rows = graph.rows(kind, "", Some((path, &owner)), 257)?;
        report.truncated |= rows.len() > 256;
        out.calls.extend(
            rows.iter()
                .take(256)
                .map(|row| strv(row, "detail").to_owned()),
        );
    }
    let trace = graph.effects(name, None, Some(path.into()), true, None)?;
    let partial = trace["truncated"] == true || trace.get("repeated_paths_omitted").is_some();
    report.truncated |= partial;
    out.incomplete = partial;
    for event in trace["effects"].as_array().unwrap() {
        out.incomplete |= event["evidence"] == "unknown" || event["kind"] == "cycle";
        if event["evidence"] == "unknown" {
            report
                .unknown
                .insert(format!("{path} / {name}: {}", strv(event, "reason")));
        } else if event["kind"] != "cycle" {
            out.effects.push(strv(event, "kind").to_owned());
        }
    }
    Ok(out)
}

fn difference(a: &[String], b: &[String], report: &mut Report) -> Vec<String> {
    let mut remaining = b.to_vec();
    let mut delta = vec![];
    for value in a {
        if let Some(index) = remaining.iter().position(|v| v == value) {
            remaining.swap_remove(index);
        } else if delta.len() < report.limit {
            delta.push(value.clone());
        } else {
            report.truncated = true;
        }
    }
    delta
}

impl Report {
    fn compare(&mut self, mut before: Definitions, mut after: Definitions, renamed: bool) {
        let keys: BTreeSet<_> = before.keys().chain(after.keys()).cloned().collect();
        for key in keys {
            let a = before.remove(&key);
            let b = after.remove(&key);
            if !renamed && a.as_ref().map(|x| &x.1) == b.as_ref().map(|x| &x.1) {
                continue;
            }
            if self.symbols.len() >= self.limit {
                self.truncated = true;
                break;
            }
            let prev = a.map(|x| x.0);
            let next = b.map(|x| x.0);
            let status = match (prev.is_some(), next.is_some()) {
                (false, true) => "added",
                (true, false) => "removed",
                _ if renamed => "renamed",
                _ => "modified",
            };
            self.symbols
                .push(json!({"name":key.0,"status":status,"before":prev,"after":next}));
        }
    }

    fn trace(&mut self, old: &Graph, new: &Graph) -> Result<()> {
        for mut symbol in std::mem::take(&mut self.symbols) {
            let from = facts(old, symbol.get("before").filter(|v| !v.is_null()), self)?;
            let to = facts(new, symbol.get("after").filter(|v| !v.is_null()), self)?;
            let incomplete: Vec<_> = [("before", from.incomplete), ("after", to.incomplete)]
                .into_iter()
                .filter_map(|(side, gap)| gap.then_some(side))
                .collect();
            symbol["incomplete_effects"] = json!(incomplete);
            symbol["added_calls"] = json!(difference(&to.calls, &from.calls, self));
            symbol["removed_calls"] = json!(difference(&from.calls, &to.calls, self));
            symbol["added_effects"] = json!(difference(&to.effects, &from.effects, self));
            symbol["removed_effects"] = json!(difference(&from.effects, &to.effects, self));
            self.symbols.push(symbol);
        }
        Ok(())
    }

    fn impact(&mut self, old: &Graph, new: &Graph, live: &Tree) -> Result<()> {
        let mut seen = BTreeSet::new();
        for symbol in &self.symbols {
            let name = strv(symbol, "name");
            if name.is_empty() || name == "<module>" {
                continue;
            }
            for (side, graph) in [("after", new), ("before", old)] {
                let def = &symbol[side];
                if def.is_null() {
                    continue;
                }
                let (rows, extra_tests, truncated) =
                    graph::edges::Edges::new(graph).changed_sites(def, self.limit)?;
                self.truncated |= truncated;
                for row in rows.iter().chain(&extra_tests) {
                    let path = strv(row, "path");
                    let owner = strv(row, "owner").split('@').next().unwrap();
                    if live.get(path).is_some_and(|id| !id.is_empty())
                        && (test_path(path) || owner.starts_with("test_"))
                    {
                        self.tests.insert((path.into(), owner.into()));
                    }
                }
                for row in rows {
                    let key = (
                        strv(&row, "path").to_owned(),
                        row["line"].as_u64(),
                        row["column"].as_u64(),
                        strv(&row, "detail").to_owned(),
                    );
                    if !seen.contains(&key) {
                        if self.callers.len() >= self.limit {
                            self.truncated = true;
                        } else {
                            seen.insert(key);
                            self.callers.push(json!({"side":side,"site":row}));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, op: &str, commit: &str) -> Value {
        self.truncated |= self.tests.len() > self.limit || self.unknown.len() > self.limit;
        let mut result = json!({"base_commit":commit,"view":op,"files":self.files,"truncated":self.truncated,
            "unknown":self.unknown.into_iter().take(self.limit).collect::<Vec<_>>(),
            "evidence":"inferred","scope":"Indexed sources. Callers and tests are candidates. Missing effects do not prove safety."});
        if op == "review" {
            result["summary"] = json!({
                "changed_symbols":self.symbols.len(),
                "symbols_with_new_effects":self.symbols.iter().filter(|s| s["added_effects"].as_array().is_some_and(|a|!a.is_empty())).count(),
                "caller_sites":self.callers.len(),
                "candidate_tests":self.tests.len().min(self.limit)
            });
        }
        if matches!(op, "diff" | "review" | "effects") {
            result["symbols"] = json!(self.symbols);
        }
        if matches!(op, "diff" | "review" | "impact") {
            result["callers"] = json!(self.callers);
        }
        if matches!(op, "diff" | "review" | "tests") {
            result["tests"] = Value::Array(
                self.tests
                    .into_iter()
                    .take(self.limit)
                    .map(|(path, owner)| json!({"path":path,"owner":owner}))
                    .collect(),
            );
        }
        result
    }
}

// Git compares only trees and the index here. Reading the working tree via
// git diff could execute project clean filters. Match unstaged moves by OID.
fn renames(root: &Path, commit: &str, old: &Tree, new: &Tree) -> Result<Tree> {
    let output = git(
        root,
        &[
            "diff",
            "--cached",
            "--no-ext-diff",
            "--ignore-submodules=all",
            "--no-textconv",
            "--relative",
            "--name-status",
            "--diff-filter=R",
            "-M",
            "-z",
            commit,
            "--",
            ".",
        ],
    )?;
    let mut fields = std::str::from_utf8(&output)?.split_terminator('\0');
    let mut moved = Tree::new();
    let mut used = BTreeSet::new();
    while let Some(status) = fields.next() {
        ensure!(status.starts_with('R'), "unexpected Git rename record");
        let from = fields.next().context("missing rename source")?;
        let to = fields.next().context("missing rename destination")?;
        if old.contains_key(from)
            && !new.contains_key(from)
            && new.contains_key(to)
            && !old.contains_key(to)
        {
            moved.insert(to.into(), from.into());
            used.insert(from.to_string());
        }
    }
    let mut deleted = BTreeMap::<_, Vec<_>>::new();
    for (path, oid) in old {
        if !new.contains_key(path) && !used.contains(path) && !oid.is_empty() {
            deleted.entry(oid).or_default().push(path);
        }
    }
    for (path, oid) in new {
        if !old.contains_key(path) && !moved.contains_key(path) {
            if let Some(from) = deleted.get_mut(oid).and_then(Vec::pop) {
                moved.insert(path.clone(), from.clone());
            }
        }
    }
    Ok(moved)
}

pub fn analyze(
    c: &Connection,
    root: &Path,
    modules: &[Language],
    q: &Value,
    commit: &str,
    skipped: &Value,
    paths: Arc<bindings::Paths>,
) -> Result<Value> {
    let r = root.to_str().context("invalid root")?;
    let limit = q["limit"].as_u64().unwrap_or(40).clamp(1, 500) as usize;
    let mut report = Report {
        limit,
        ..Default::default()
    };
    let (base, configs) = tree(root, modules, commit)?;
    let blob = |oid: &str| git(root, &["cat-file", "blob", oid]);
    let read = |path: &str| -> Result<Option<Vec<u8>>> {
        let Some(id) = configs.get(path) else {
            return Ok(None);
        };
        ensure!(!id.is_empty(), "oversize Git configuration: {path}");
        Ok(Some(blob(id)?))
    };
    let mut inputs = bindings::Inputs::default();
    for path in configs.keys() {
        let name = path.rsplit('/').next().unwrap();
        if matches!(
            name,
            "package.json" | "tsconfig.json" | "tsconfig.base.json" | "jsconfig.json"
        ) || path == "pnpm-workspace.yaml"
        {
            if let Some(bytes) = read(path)? {
                inputs.observe(path, &bytes);
            }
        }
    }
    let old = Graph {
        row_time: Default::default(),
        modules,
        c,
        root: BASE,
        config: config(read)?,
        paths: Arc::new(inputs.resolve_with(read)?),
    };
    let config = config(|p| {
        let path = root.join(p);
        if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            Ok(Some(fs::read(path)?))
        } else {
            Ok(None)
        }
    })?;
    let new = Graph {
        row_time: Default::default(),
        modules,
        c,
        root: r,
        config,
        paths,
    };
    let mut live = c
        .prepare("SELECT path,oid FROM files JOIN blobs ON files.blob=blobs.id WHERE root=?")?
        .query_map([r], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Tree>>()?;
    for path in skipped.as_array().unwrap().iter().filter_map(Value::as_str) {
        report
            .unknown
            .insert(format!("{path}: skipped working file"));
        live.insert(path.to_owned(), String::new());
        c.execute(
            "DELETE FROM files WHERE root=? AND path=?",
            params![r, path],
        )?;
    }
    let moves = renames(root, commit, &base, &live)?;
    let sources: BTreeSet<_> = moves.values().collect();
    let changed: BTreeSet<_> = base
        .keys()
        .chain(live.keys())
        .filter(|p| base.get(*p) != live.get(*p))
        .collect();
    c.execute(
        "INSERT INTO files SELECT ?1,path,stamp,blob FROM files WHERE root=?2",
        params![BASE, r],
    )?;
    for path in &changed {
        c.execute(
            "DELETE FROM files WHERE root=? AND path=?",
            params![BASE, path],
        )?;
    }
    for (count, path) in changed
        .into_iter()
        .filter(|p| !sources.contains(p))
        .enumerate()
    {
        if count >= MAX_FILES {
            report.truncated = true;
            break;
        }
        let from = moves.get(path).unwrap_or(path);
        let status = if from != path {
            "renamed"
        } else if !base.contains_key(path) {
            "added"
        } else if !live.contains_key(path) {
            "deleted"
        } else {
            "modified"
        };
        let visible = count < limit;
        if visible {
            report
                .files
                .push(json!({"path":path,"status":status,"previous_path":moves.get(path)}));
            if live.contains_key(path) && test_path(path) {
                report.tests.insert((path.clone(), "<file>".into()));
            }
        } else {
            report.truncated = true;
        }
        let mut before = Definitions::new();
        if let Some(oid) = base.get(from) {
            if oid.is_empty() {
                report
                    .unknown
                    .insert(format!("{from}: oversized base blob"));
                continue;
            }
            let bytes = blob(oid)?;
            let Ok(source) = std::str::from_utf8(&bytes) else {
                report
                    .unknown
                    .insert(format!("{from}: non-UTF-8 base blob"));
                continue;
            };
            let lang = languages::for_path(modules, from).context("missing base language")?;
            let id = index::blob_id(lang, &bytes);
            if !c
                .prepare_cached("SELECT 1 FROM blobs WHERE id=?")?
                .exists([&id])?
            {
                index::store_blob(c, &id, &bytes, lang.parse(source)?)?;
            }
            c.execute(
                "INSERT INTO files VALUES(?,?,'',?)",
                params![BASE, from, id],
            )?;
            if visible {
                before = definitions(&old, from, source, &mut report)?;
            }
        }
        if !visible {
            continue;
        }
        let mut after = Definitions::new();
        if let Some(oid) = live.get(path) {
            if oid.is_empty() {
                continue;
            }
            let file = root.join(path);
            ensure!(
                file.canonicalize()? == file,
                "working file changed during analysis"
            );
            let source = fs::read_to_string(file)?;
            let lang = languages::for_path(modules, path).context("missing working language")?;
            let id = index::blob_id(lang, source.as_bytes());
            ensure!(
                c.prepare_cached("SELECT 1 FROM files WHERE root=? AND path=? AND blob=?")?
                    .exists(params![r, path, id])?,
                "working file changed during analysis"
            );
            after = definitions(&new, path, &source, &mut report)?;
        }
        report.compare(before, after, from != path);
    }
    // Complete the base overlay before traversing edges across changed files.
    let op = strv(q, "op");
    if matches!(op, "diff" | "review" | "effects") {
        report.trace(&old, &new)?;
    }
    if op != "effects" {
        report.impact(&old, &new, &live)?;
    }
    Ok(report.finish(op, commit))
}
