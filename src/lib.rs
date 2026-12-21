//! Local content-addressed source facts and bounded semantic queries.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
pub mod batch;
mod bindings;
mod changes;
pub mod context;
mod cross_check;
mod flow;
mod graph;
pub mod handles;
mod index;
pub mod inspect;
pub mod languages;
mod lsp;
mod memory;
mod packages;
pub mod parser;
mod path;
mod rename;
pub use rename::explicit::MAX_EDITS;
pub use rename::{render as render_rename, render_rename_review, validate_preview};
pub mod route;
mod scan;
mod watch;
fn hash(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}
fn strv<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path, default: T) -> Result<T> {
    match fs::read(path) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default),
        Err(e) => Err(e.into()),
    }
}
pub use memory::budget;
pub struct Ledger {
    lsp: lsp::Pool,
    handles: handles::Cache,
    scans: scan::Cache,
    watches: watch::Cache,
    languages: languages::Cache,
    pub home: PathBuf,
    pub modules: Vec<parser::Module>,
}
impl Ledger {
    pub fn new(home: PathBuf) -> Self {
        Self {
            lsp: Default::default(),
            handles: Default::default(),
            scans: Default::default(),
            watches: Default::default(),
            home,
            modules: vec![],
            languages: Default::default(),
        }
    }
    pub fn query(&self, q: &Value) -> Result<Value> {
        let exclusive = matches!(
            strv(q, "op"),
            "compact" | "clean" | "edit" | "apply" | "rename" | "index" | "verify"
        );
        // WAL readers can share a snapshot. A competing writer can invalidate a
        // deferred transaction before promotion. Retry once with a writer lock.
        match self.execute(q, exclusive) {
            Err(e)
                if !exclusive
                    && e.downcast_ref::<rusqlite::Error>()
                        .and_then(|e| e.sqlite_error_code())
                        == Some(rusqlite::ErrorCode::DatabaseBusy) =>
            {
                self.execute(q, true)
            }
            other => other,
        }
    }
    fn execute(&self, q: &Value, exclusive: bool) -> Result<Value> {
        let op = strv(q, "op");
        let root = Path::new(strv(q, "root"));
        ensure!(
            root.is_absolute() && root.is_dir(),
            "absolute project directory required"
        );
        let root = root.canonicalize()?;
        let _hybrid = if q.get("hybrid").is_some() || op == "decline" {
            ensure!(q["hybrid"] == true, "expected hybrid=true");
            if op == "decline" {
                ensure!(
                    q.as_object()
                        .unwrap()
                        .keys()
                        .all(|k| matches!(k.as_str(), "op" | "root" | "hybrid")),
                    "decline accepts only a hybrid root"
                );
            }
            let guard = rename::hybrid::begin(&self.home, &root, q)?;
            if op == "decline" {
                return Ok(json!({"hybrid":true,"outcome":"declined"}));
            }
            Some(guard)
        } else {
            None
        };
        inspect::validate(q)?;
        handles::validate(q)?;
        if let Some(reuse) = q.get("reuse_lsp") {
            ensure!(reuse.is_boolean(), "reuse_lsp must be boolean");
            ensure!(
                reuse == false
                    || matches!(strv(q, "op"), "lsp" | "rename")
                    || q["verify_lsp"] == true,
                "reuse_lsp requires lsp, rename preview or verify_lsp"
            );
        }
        ensure!(
            op == "edit" || q.get("edits").is_none(),
            "edits require op edit"
        );
        if op == "batch" {
            batch::validate(q)?;
        }
        ensure!(
            q.get("scope").is_none() || (op == "impact" && q["changed"] != true),
            "scope requires a symbol impact query"
        );
        ensure!(
            op != "impact" || q["changed"] != true || q.get("depth").is_none(),
            "impact depth requires a symbol query"
        );
        let context = context::parse(q)?;
        let watched = q["watch"] == true;
        ensure!(
            !watched || op == "inspect" || op == "batch" || batch::READS.contains(&op),
            "watch requires a parser read"
        );
        let r = root.to_str().context("invalid path")?;
        let changed = matches!(op, "diff" | "review") || q["changed"] == true;
        ensure!(
            changed || q.get("base").is_none(),
            "base requires diff, review or --changed"
        );
        ensure!(op != "tests" || changed, "tests requires --changed");
        if changed {
            ensure!(
                !watched,
                "Git change queries require a fresh scan without --watch"
            );
            ensure!(
                matches!(op, "diff" | "review" | "impact" | "effects" | "tests")
                    && strv(q, "name").is_empty()
                    && q.get("file").is_none(),
                "expected diff, review or impact/effects/tests --changed without a name or file"
            );
        }
        // Reject unknown, expired and ambiguous handles before scanning a workspace.
        let saved = q
            .get("handle")
            .or_else(|| q.get("compare"))
            .map(|_| self.handles.select(r, q))
            .transpose()?;
        let target = saved.as_ref().map_or(q, |(_, item)| item);
        let check = cross_check::requested(q, strv(target, "name"))?;
        let modules = self.languages.snapshot(&self.home, &self.modules)?;
        if op == "languages" {
            return languages::manage(&self.home, "list", "");
        }
        if op == "doctor" {
            let memory = memory::Budget::estimate(&root, &modules);
            return Ok(
                json!({"providers":lsp::doctor(&self.home,&modules)?,"budget_mib":memory.tree_mib,"memory":memory,"pid":std::process::id()}),
            );
        }
        if op == "lsp" {
            return lsp::run(self, &root, q, &modules, None);
        }
        let route_reason = if matches!(op, "route" | "find") {
            match route::plan(&root, &modules, q)? {
                route::Plan::Lexical(answer)
                    if answer["scan_incomplete"] == true
                        && answer["items"] == json!([])
                        && self.home.join("ledger-v1.sqlite").is_file() =>
                {
                    let c = index::open(&self.home)?;
                    let indexed: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM roots WHERE root=?)",
                        [r],
                        |row| row.get(0),
                    )?;
                    if !indexed {
                        return Ok(answer);
                    }
                    Some("partial text scan without hits, using existing index")
                }
                route::Plan::Lexical(answer) => return Ok(answer),
                route::Plan::Graph(reason) => Some(reason),
            }
        } else {
            None
        };
        let mut c = index::open(&self.home)?;
        if op == "compact" {
            return index::compact(&c);
        }
        let mut tx = if exclusive {
            c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?
        } else {
            c.transaction()?
        };
        if op == "clean" {
            index::clean(&tx, r)?;
            tx.commit()?;
            self.handles.clean(r);
            return Ok(json!({"cleaned":r}));
        }
        let base = changed.then(|| changes::resolve(&root, q)).transpose()?;
        let start = std::time::Instant::now();
        let (status, paths) = if op == "dependency" {
            (json!({"skipped":[]}), Arc::default())
        } else {
            let mode = if op == "edit" {
                "verify"
            } else if q["save_result"] == true
                || saved.is_some()
                || (op == "inspect" && q["verify_lsp"] == true)
            {
                // These bind an answer to one generation of the sources.
                "handle"
            } else {
                op
            };
            index::refresh(self, &tx, &root, &modules, mode, watched)?
        };
        let refresh_us = start.elapsed().as_micros();
        let mut resolved = None;
        if let Some((generation, item)) = &saved {
            // A comparison looks back on purpose. Everything else needs the
            // generation that produced the handle.
            ensure!(
                q.get("compare").is_some() || status["generation"] == *generation,
                "stale result handle; repeat search"
            );
            if q.get("compare").is_some() {
                let mut next = q.clone();
                next["saved"] = item.clone();
                resolved = Some(next);
            } else if op != "expand" {
                resolved = Some(handles::resolve(&tx, r, q, item)?);
            }
        }
        let q = resolved.as_ref().unwrap_or(q);
        let mut result = match op {
            _ if changed => {
                let mut overlay = tx.savepoint()?;
                let result = changes::analyze(
                    &overlay,
                    &root,
                    &modules,
                    q,
                    base.as_deref().context("missing Git base")?,
                    &status["skipped"],
                    paths,
                )?;
                overlay.rollback()?;
                result
            }
            "status" | "index" | "verify" => status.clone(),
            "edit" => {
                return rename::explicit::preview(tx, &self.home, &root, &status, q, &modules)
            }
            "apply" => {
                let _guard = self.lsp.invalidate()?;
                return rename::apply(tx, &self.home, &root, &status, q, &modules);
            }
            "rename" => {
                let graph = graph::Graph {
                    row_time: Default::default(),
                    modules: &modules,
                    paths,
                    c: &tx,
                    root: r,
                    config: Value::Null,
                };
                let request = rename::resolve(&graph, q)?;
                // Keep parser limits separate from the complete LSP edit list.
                // Preview checks that this indexed generation still holds.
                let parser = graph.query(&json!({"op":"diagnostics"}), 16)?;
                tx.commit()?;
                let mut v = lsp::run(
                    self,
                    &root,
                    &request,
                    &modules,
                    status["files"].as_u64().map(|n| n as usize),
                )?;
                if v.get("result").is_some() {
                    let tx =
                        c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let (fresh, paths) =
                        index::refresh(self, &tx, &root, &modules, "verify", false)?;
                    ensure!(
                        fresh["generation"] == status["generation"],
                        "workspace changed during preview"
                    );
                    rename::preview(
                        tx,
                        &self.home,
                        &root,
                        (&status, paths),
                        &request,
                        &modules,
                        &mut v,
                    )?;
                    v["review"]["parser"] = parser;
                }
                if q["hybrid"] == true {
                    v["hybrid"] = json!(true);
                }
                return Ok(v);
            }
            _ => {
                let graph = graph::Graph {
                    row_time: Default::default(),
                    modules: &modules,
                    paths,
                    c: &tx,
                    root: r,
                    config: {
                        let current = root.join(".astlynx.json");
                        let path = if current.try_exists()? {
                            current
                        } else {
                            root.join(".semledger.json")
                        };
                        read_json(&path, json!({}))?
                    },
                };
                if let Some(reason) = route_reason {
                    route::graph_result(&graph, q, reason)?
                } else if op == "batch" {
                    batch::run(&graph, q, &status, refresh_us)?
                } else if op == "dependency" {
                    graph.dependency(q)?
                } else {
                    let limit = q["limit"]
                        .as_u64()
                        .unwrap_or(if op == "inspect" { 12 } else { 40 })
                        .clamp(1, 500) as usize;
                    let mut page = if op == "expand" {
                        let (_, mut item) = saved.context("result handle required")?;
                        item["rank"] = json!(q["item"].as_u64().unwrap_or(1));
                        json!({"evidence":"inferred","basis":"saved declaration; no binding guarantee",
                    "items":[item],"truncated":false})
                    } else {
                        graph.query(q, limit)?
                    };
                    if check {
                        cross_check::attach(&graph, q, &status, &mut page, limit)?;
                    }
                    if let Some(mode) = context {
                        context::attach(&graph, &mut page, mode)?;
                    }
                    page
                }
            }
        };
        if status["refresh"] == "watch-hit" {
            // A delayed event can pair older facts with live resolver inputs.
            // Keep any new memos local to this request.
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        if q["save_result"] == true && (op != "inspect" || result["status"] == "resolved") {
            self.handles.save(&c, r, &status, &mut result)?;
            if op == "inspect" {
                result.as_object_mut().unwrap().remove("items");
            }
        }
        if watched && op != "batch" {
            result["refresh"] = status["refresh"].clone();
            result["generation"] = status["generation"].clone();
        }
        if status["skipped"] != json!([]) {
            result["skipped"] = status["skipped"].clone();
            if matches!(op, "path" | "explain" | "find" | "inspect" | "route") {
                result["incomplete"] = json!(true);
            }
        }
        if check {
            cross_check::verification(self, &root, &modules, q, &mut result);
        } else if q["verify_lsp"] == true && op == "inspect" {
            inspect::edge::verify(self, &mut c, &root, &modules, q, &status, &mut result)?;
        } else if q["verify_lsp"] == true && matches!(op, "callers" | "callees" | "impact") {
            graph::verify_call(self, &root, &modules, q, &mut result);
        }
        if op == "route" && q["verify_lsp"] == true {
            let sites = if q["task"] == "impact" {
                &mut result
            } else {
                &mut result["calls"]
            };
            graph::verify_call(self, &root, &modules, q, sites);
        }
        Ok(result)
    }
}
