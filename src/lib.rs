//! Local content-addressed source facts and bounded semantic queries.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod bindings;
mod changes;
mod graph;
mod index;
pub mod languages;
mod lsp;
mod packages;
pub mod parser;
mod path;
mod rename;
mod scan;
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
pub fn budget() -> u64 {
    std::env::var("ASTLYNX_MIB")
        .or_else(|_| std::env::var("SEMLEDGER_MIB"))
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2048)
}
pub struct Ledger {
    scans: scan::Cache,
    languages: languages::Cache,
    pub home: PathBuf,
    pub modules: Vec<parser::Module>,
}
impl Ledger {
    pub fn new(home: PathBuf) -> Self {
        Self {
            scans: Default::default(),
            home,
            modules: vec![],
            languages: Default::default(),
        }
    }
    pub fn query(&self, q: &Value) -> Result<Value> {
        let exclusive = matches!(
            strv(q, "op"),
            "compact" | "clean" | "apply" | "rename" | "index" | "verify"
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
        let name = strv(q, "name");
        let root = Path::new(strv(q, "root"));
        ensure!(
            root.is_absolute() && root.is_dir(),
            "absolute project directory required"
        );
        let root = root.canonicalize()?;
        let r = root.to_str().context("invalid path")?;
        let changed = matches!(op, "diff" | "review") || q["changed"] == true;
        ensure!(
            changed || q.get("base").is_none(),
            "base requires diff, review or --changed"
        );
        ensure!(op != "tests" || changed, "tests requires --changed");
        if changed {
            ensure!(
                matches!(op, "diff" | "review" | "impact" | "effects" | "tests")
                    && name.is_empty()
                    && q.get("file").is_none(),
                "expected diff, review or impact/effects/tests --changed without a name or file"
            );
        }
        let modules = self.languages.snapshot(&self.home, &self.modules)?;
        if op == "languages" {
            return languages::manage(&self.home, "list", "");
        }
        if op == "doctor" {
            return Ok(
                json!({"providers":lsp::doctor(&self.home,&modules)?,"budget_mib":budget(),"pid":std::process::id()}),
            );
        }
        if op == "lsp" {
            return lsp::run(&self.home, &root, q, &modules);
        }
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
            return Ok(json!({"cleaned":r}));
        }
        let base = changed.then(|| changes::resolve(&root, q)).transpose()?;
        let (status, paths) = if op == "dependency" {
            (json!({"skipped":[]}), bindings::Paths::default())
        } else {
            index::refresh(&self.scans, &tx, &root, &modules, op)?
        };
        let result = match op {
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
            "apply" => rename::apply(&self.home, &root, &status["generation"], strv(q, "token"))?,
            "rename" => {
                tx.commit()?;
                let mut v = lsp::run(&self.home, &root, q, &modules)?;
                if v.get("result").is_some() {
                    let tx =
                        c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let (fresh, _) = index::refresh(&self.scans, &tx, &root, &modules, "verify")?;
                    ensure!(
                        fresh["generation"] == status["generation"],
                        "workspace changed during preview"
                    );
                    rename::preview(
                        &tx,
                        &self.home,
                        &root,
                        &status["generation"],
                        strv(q, "new_name"),
                        &mut v,
                    )?;
                    tx.commit()?;
                }
                return Ok(v);
            }
            _ => {
                ensure!(
                    !name.is_empty()
                        || matches!(
                            op,
                            "symbols" | "imports" | "diagnostics" | "types" | "implementations"
                        ),
                    "name required"
                );
                let graph = graph::Graph {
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
                if op == "dependency" {
                    graph.dependency(q)?
                } else {
                    graph.query(q, q["limit"].as_u64().unwrap_or(40).clamp(1, 500) as usize)?
                }
            }
        };
        tx.commit()?;
        let mut result = result;
        if q["verify_lsp"] == true && matches!(op, "callers" | "callees" | "impact") {
            graph::verify_call(&self.home, &root, &modules, q, &mut result);
        }
        if status["skipped"] != json!([]) {
            result["skipped"] = status["skipped"].clone();
            if matches!(op, "path" | "explain") {
                result["incomplete"] = json!(true);
            }
        }
        Ok(result)
    }
}
