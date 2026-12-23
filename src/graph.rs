use crate::*;
pub(crate) mod edges;
mod find;
mod verify;
use rusqlite::{params, Connection};
use std::collections::{BTreeSet, VecDeque};
pub(crate) use verify::{verify_call, verify_site};

pub struct Graph<'a> {
    pub modules: &'a [languages::Language],
    pub c: &'a Connection,
    pub root: &'a str,
    pub config: Value,
    pub row_time: std::cell::Cell<std::time::Duration>,
    pub paths: Arc<bindings::Paths>,
}
impl Graph<'_> {
    fn family(&self, path: &str) -> Option<&str> {
        languages::for_path(self.modules, path).map(|m| m.family())
    }

    pub(crate) fn rows(
        &self,
        kind: &str,
        name: &str,
        scope: Option<(&str, &str)>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        self.rows_in(kind, name, scope, None, limit)
    }

    fn rows_in(
        &self,
        kind: &str,
        name: &str,
        scope: Option<(&str, &str)>,
        directory: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        self.visit_rows(kind, name, scope, directory, Some(limit), |row| {
            rows.push(row);
            Ok(true)
        })?;
        Ok(rows)
    }

    // When candidates can be discarded or expanded, let the visitor stop at
    // the first extra output row instead of limiting the input candidates.
    pub(crate) fn visit_rows(
        &self,
        kind: &str,
        name: &str,
        scope: Option<(&str, &str)>,
        directory: Option<&str>,
        limit: Option<usize>,
        mut visit: impl FnMut(Value) -> Result<bool>,
    ) -> Result<()> {
        // Without a file the facts of the name come first. The planner may
        // otherwise look for them in one file after another.
        let join = match scope.is_none() && directory.is_none() {
            true => "CROSS JOIN",
            false => "JOIN",
        };
        let mut sql=format!("SELECT path,line,col,name,owner,detail FROM facts t {join} blobs b ON b.seq=t.blob {join} files f ON f.blob=b.id WHERE f.root=?1 AND kind=?2");
        if !name.is_empty() {
            sql.push_str(" AND name=?3")
        } else {
            sql.push_str(" AND ?3=''")
        }
        if directory.is_some() {
            sql.push_str(" AND instr(path,?4)=1 AND ?5=''")
        } else if scope.is_some_and(|(_, owner)| owner.is_empty()) {
            sql.push_str(" AND path=?4 AND ?5=''")
        } else if scope.is_some() {
            sql.push_str(" AND path=?4 AND owner=?5 AND kind!='references'")
        } else {
            sql.push_str(" AND ?4='' AND ?5=''")
        }
        sql.push_str(" ORDER BY path,line,col LIMIT ?6");
        let (path, owner) = scope.unwrap_or_default();
        let path = directory.unwrap_or(path);
        let mut start = std::time::Instant::now();
        let limit = limit.map_or(-1, |n| n as i64);
        let mut stmt = self.c.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![self.root, kind, name, path, owner, limit], |r| {
            Ok(json!({
                "path":r.get::<_,String>(0)?,
                "line":r.get::<_,i64>(1)?,
                "column":r.get::<_,i64>(2)?,
                "name":r.get::<_,String>(3)?,
                "owner":r.get::<_,String>(4)?,
                "detail":r.get::<_,String>(5)?
            }))
        })?;
        for row in rows {
            self.row_time.set(self.row_time.get() + start.elapsed());
            if !visit(row?)? {
                return Ok(());
            }
            start = std::time::Instant::now();
        }
        self.row_time.set(self.row_time.get() + start.elapsed());
        Ok(())
    }
    fn module(&self, site: &Value) -> Result<String> {
        let bindings = self.rows(
            "package",
            strv(site, "detail"),
            Some((strv(site, "path"), "<module>")),
            1,
        )?;
        Ok(bindings
            .first()
            .map(|b| strv(b, "detail").to_owned())
            .unwrap_or_default())
    }

    fn local_import(
        &self,
        site: &Value,
        module: &str,
        deps: &mut BTreeSet<String>,
    ) -> Result<Option<(String, String)>> {
        let name = strv(site, "name");
        let Some(language) = languages::for_path(self.modules, strv(site, "path")) else {
            return Ok(None);
        };
        if language.package.meta.resolver != "node" {
            let Some(base) = bindings::relative(strv(site, "path"), module) else {
                return Ok(None);
            };
            let mut candidates = BTreeSet::new();
            for ext in &language.extensions {
                let path = if base.ends_with(&format!(".{ext}")) {
                    base.clone()
                } else {
                    format!("{base}.{ext}")
                };
                if self
                    .rows("definitions", name, Some((&path, "<module>")), 2)?
                    .len()
                    == 1
                {
                    candidates.insert(path);
                }
            }
            return Ok(if candidates.len() == 1 {
                candidates.pop_first().map(|path| (path, name.to_owned()))
            } else {
                None
            });
        }
        self.node_import(site, module, deps)
    }

    pub fn query(&self, q: &Value, limit: usize) -> Result<Value> {
        let op = strv(q, "op");
        let name = strv(q, "name");
        let file = strv(q, "file");
        ensure!(
            !name.is_empty()
                || q.get("saved").is_some()
                || matches!(
                    op,
                    "symbols" | "imports" | "diagnostics" | "types" | "implementations"
                ),
            "name required"
        );
        let file = if file.is_empty() {
            None
        } else {
            ensure!(
                matches!(
                    op,
                    "definitions"
                        | "callers"
                        | "impact"
                        | "callees"
                        | "path"
                        | "explain"
                        | "inspect"
                        | "effects"
                        | "purity"
                        | "determinism"
                        | "idempotence"
                        | "transactions"
                        | "invariants"
                ),
                "file scope unsupported for this operation"
            );
            let root = Path::new(self.root);
            let path = root.join(file).canonicalize()?;
            ensure!(path.is_file(), "source file required");
            Some(
                path.strip_prefix(root)
                    .context("file outside project")?
                    .to_str()
                    .context("invalid filename")?
                    .to_owned(),
            )
        };
        let mut rows;
        match op {
            "symbols" | "definitions" | "references" | "imports" | "types" | "implementations"
            | "diagnostics" => {
                rows = self.rows(
                    match op {
                        "symbols" => "definitions",
                        _ => op,
                    },
                    name,
                    file.as_deref().map(|p| (p, "")),
                    limit + 1,
                )?;
            }
            "callers" | "impact" | "callees" => {
                return edges::Edges::new(self).query(q, file.as_deref(), limit);
            }
            "inspect" => {
                return match q.get("saved") {
                    Some(saved) => self.compare(q, file, saved, limit),
                    None => self.inspect(q, file, limit),
                }
            }
            "path" | "explain" => return self.trace(q, file, None, limit),
            "effects" | "purity" | "determinism" | "idempotence" | "transactions"
            | "invariants" => return self.effects(name, None, file, false, None),
            _ => bail!("unsupported operation {op}"),
        }
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        let mut response = json!({"evidence":"inferred","basis":"syntax and spelling; no binding guarantee","items":rows,"truncated":truncated});
        if op == "diagnostics" {
            let mut coverage = self.rows("coverage", "", None, limit + 1)?;
            response["coverage_truncated"] = json!(coverage.len() > limit);
            coverage.truncate(limit);
            response["partial_extraction"] = json!(coverage);
        }
        Ok(response)
    }
    pub fn dependency(&self, q: &Value) -> Result<Value> {
        ensure!(
            !strv(q, "module").is_empty() && !strv(q, "name").is_empty(),
            "module and export name required"
        );
        self.effects(strv(q, "name"), Some(q), None, false, None)
    }
    pub(crate) fn effects(
        &self,
        name: &str,
        request: Option<&Value>,
        file: Option<String>,
        project_only: bool,
        mut trace: Option<&mut path::Trace>,
    ) -> Result<Value> {
        let mut libraries = packages::Libraries::new(
            self.modules,
            self.c,
            self.root,
            &self.config,
            request.is_some_and(|q| q["require"] == true),
        );
        let p = params![self.root, name];
        if request.is_none() && file.is_none() && trace.is_none() {
            if let Some(data) = self
                .c
                .query_row("SELECT result FROM memo WHERE root=? AND name=?", p, |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            {
                let mut result: Value = serde_json::from_str(&data)?;
                result["cached"] = json!(true);
                return Ok(result);
            }
        }
        let mut deps = BTreeSet::new();
        let mut queue = VecDeque::from([(name.to_owned(), Vec::<Value>::new(), file.clone())]);
        // Functions reached again by another path. They follow once every
        // function was seen, so that they never hide a kind of effect.
        let mut repeats = VecDeque::new();
        let mut repeats_omitted = 0;
        let mut events = vec![];
        let mut expanded = BTreeSet::new();
        let mut truncated = false;
        if let Some(q) = request {
            queue.clear();
            libraries.follow(
                strv(q, "file"),
                strv(q, "module"),
                name,
                vec![],
                &mut events,
            );
        }
        let mut visits = 0;
        let mut replayed = false;
        loop {
            let (again, (symbol, mut chain, bound)) = match queue.pop_front() {
                Some(next) => (false, next),
                None => match repeats.pop_front() {
                    Some(next) => (true, next),
                    None => break,
                },
            };
            visits += 1;
            if visits > 512 || expanded.len() >= 256 || events.len() >= 256 || chain.len() > 32 {
                if again || replayed {
                    repeats_omitted += 1 + repeats.len() + queue.len();
                } else {
                    truncated = true;
                }
                break;
            }
            replayed |= again;
            deps.insert(symbol.clone());
            let module = project_only && symbol == "<module>" && chain.is_empty();
            let start = trace.as_ref().and_then(|t| t.start.clone());
            let defs = if module {
                vec![json!({"path":bound,"name":symbol})]
            } else if let Some(start) = start.filter(|_| chain.is_empty()) {
                vec![start]
            } else {
                self.rows("definitions", &symbol, bound.as_deref().map(|p| (p, "")), 2)?
            };
            if defs.len() != 1 {
                events.push(json!({"chain":chain,"kind":"unresolved","evidence":"unknown","reason":if defs.is_empty(){"missing definition or external dependency"}else{"ambiguous definitions"},"target":symbol}));
                continue;
            }
            let d = &defs[0];
            if let Some(caller) = chain.last() {
                if self.family(strv(caller, "path")) != self.family(strv(d, "path")) {
                    events.push(json!({"chain":chain,"kind":"unresolved","evidence":"unknown","reason":"cross-language spelling","target":symbol}));
                    continue;
                }
            }
            if !expanded.insert((symbol.clone(), strv(d, "path").to_owned())) && !again {
                if trace.is_none() {
                    repeats.push_back((symbol, chain, bound));
                }
                continue;
            }
            if let Some(trace) = trace.as_deref_mut() {
                trace.visit(d, &mut chain);
            }
            let id = if module { symbol.clone() } else { key(d) };
            let scope = Some((strv(d, "path"), id.as_str()));
            let contract = &self.config["contracts"][&symbol];
            if let Some(items) = contract["effects"].as_array() {
                for e in items.iter().filter(|e| e.is_string()).take(32) {
                    events.push(json!({"kind":e,"chain":chain,"site":d,"evidence":"declared","reason":"function contract"}))
                }
            }
            let models = languages::for_path(self.modules, strv(d, "path"))
                .map(|language| &language.models)
                .filter(|registry| registry.active());
            let matches = if models.is_some() {
                self.rows("library_model", "", scope, 256)?
            } else {
                vec![]
            };
            let mut annotations = std::collections::HashMap::new();
            if self.family(strv(d, "path")) == Some("ecmascript") {
                let facts = self.rows("behavior", "", scope, 257)?;
                truncated |= facts.len() > 256;
                for meta in facts {
                    let pos = (meta["line"].as_u64(), meta["column"].as_u64());
                    annotations.insert(pos, serde_json::from_str::<Value>(strv(&meta, "detail"))?);
                }
            }
            for kind in [
                "boundary",
                "parameter_call",
                "effect",
                "model",
                "diagnostics",
                "coverage",
                "calls",
                "imported",
            ] {
                let rows = self.rows(kind, "", scope, 257)?;
                if rows.len() > 256 {
                    truncated = true
                }
                for site in rows.into_iter().take(256) {
                    if events.len() >= 256 || queue.len() >= 512 {
                        if again {
                            repeats_omitted += 1;
                        } else {
                            truncated = true;
                        }
                        break;
                    }
                    let mut target = strv(&site, "name");
                    let resolved;
                    let expr = strv(&site, "detail");
                    let mut path = chain.clone();
                    path.push(json!({"from":symbol,"via":expr,"path":site["path"],"line":site["line"],"column":site["column"]}));
                    if let Some(meta) =
                        annotations.get(&(site["line"].as_u64(), site["column"].as_u64()))
                    {
                        let step = path.last_mut().unwrap();
                        for key in ["scope", "target", "timing", "condition"] {
                            if let Some(v) = meta.get(key) {
                                step[key] = v.clone();
                            }
                        }
                        if meta["array_mutator"] == true && kind == "calls" {
                            events.push(json!({"kind":"mutation.array","chain":path,"evidence":"inferred","reason":"array parameter mutator"}));
                            continue;
                        }
                    }
                    if matches!(kind, "parameter_call" | "boundary") {
                        events.push(json!({"kind":if kind=="parameter_call"{"dispatch"}else{"factory"},"chain":path,"evidence":"unknown","reason":if kind=="parameter_call"{"parameter callback"}else{"factory result not resolved"}}));
                        continue;
                    }
                    if !matches!(kind, "calls" | "imported") {
                        events.push(json!({"kind":target,"chain":path,"evidence":match kind{"effect"=>"proven","model"=>"inferred",_=>"unknown"},"reason":"syntax at site only; execution and visibility unproven"}));
                        continue;
                    }
                    deps.insert(target.into());
                    if let Some(custom) = self.config["models"][expr].as_array() {
                        for e in custom.iter().filter(|e| e.is_string()).take(32) {
                            events.push(json!({"kind":e,"chain":path,"evidence":"declared","reason":"configured library model"}))
                        }
                        continue;
                    }
                    if let Some(registry) = models {
                        if !matches.is_empty() {
                            deps.insert("<module-paths>".into());
                        }
                        if registry.apply(&matches, &site, self, &path, &mut events)? {
                            continue;
                        }
                    }
                    let mut destination = None;
                    if kind == "imported" {
                        deps.insert("<module-paths>".into());
                        let module = self.module(&site)?;
                        if let Some((file, original)) =
                            self.local_import(&site, &module, &mut deps)?
                        {
                            destination = Some(file);
                            resolved = original;
                            target = &resolved;
                        } else {
                            let file = strv(d, "path");
                            if project_only
                                || languages::for_path(self.modules, file)
                                    .is_none_or(|m| m.package.meta.resolver != "node")
                            {
                                events.push(json!({"kind":"unresolved","chain":path,"evidence":"unknown","reason":"unresolved language import"}));
                                continue;
                            }
                            if again {
                                repeats_omitted += 1;
                                continue;
                            }
                            let default = !self
                                .rows("default_import", expr, Some((file, "<module>")), 1)?
                                .is_empty();
                            libraries.follow(
                                file,
                                &module,
                                if default { "default" } else { target },
                                path,
                                &mut events,
                            );
                            continue;
                        }
                    }
                    let dynamic = expr.contains(['.', '[', '(', '?', ':']);
                    if !dynamic && !self.rows("definitions", target, None, 1)?.is_empty() {
                        if destination.is_none()
                            && !self
                                .rows("definitions", target, Some((strv(d, "path"), "")), 1)?
                                .is_empty()
                        {
                            destination = Some(strv(d, "path").to_owned());
                        }
                        if path.iter().any(|e| {
                            e["from"] == target
                                && destination.as_ref().is_none_or(|p| e["path"] == *p)
                        }) {
                            events.push(json!({"kind":"cycle","chain":path,"evidence":"inferred","reason":"recursive spelling"}))
                        } else {
                            queue.push_back((target.to_owned(), path, destination))
                        }
                        continue;
                    }
                    if expr == "db.increment" {
                        events.push(json!({"kind":"mutation.increment","chain":path,"evidence":"inferred","reason":"increment API spelling"}));
                    }
                    let mut inferred = model(expr);
                    if let Some(language) = languages::for_path(self.modules, strv(d, "path")) {
                        let rules = &language.package.effects;
                        if let Some(value) = rules.models.get(expr) {
                            inferred = Some(value.as_str())
                        }
                        for rule in &rules.conditional {
                            if rule.calls.iter().any(|e| e == expr)
                                && self
                                    .rows("imports", "", Some((strv(d, "path"), "<module>")), 256)?
                                    .iter()
                                    .any(|i| strv(i, "detail").trim() == rule.requires)
                            {
                                inferred = Some(&rule.kind);
                            }
                        }
                    }
                    if let Some(model) = inferred {
                        events.push(json!({"kind":model,"chain":path,"evidence":"inferred","reason":"call spelling model"}));
                    } else if dynamic {
                        events.push(json!({"kind":"dispatch","chain":path,"evidence":"unknown","reason":"qualified, dynamic or external call"}))
                    } else {
                        queue.push_back((target.to_owned(), path, destination))
                    }
                }
            }
        }
        truncated |= libraries.truncated;
        if truncated {
            events.push(json!({"kind":"incomplete","chain":[],"evidence":"unknown","reason":"graph traversal limit"}));
        }
        for event in &mut events {
            let count = event["chain"].as_array().map_or(0, Vec::len);
            event["direct"] = json!(if event.get("site").is_some() {
                count == 0
            } else {
                count <= 1
            });
        }
        let kinds: BTreeSet<&str> = events
            .iter()
            .filter(|e| {
                let local = e["chain"]
                    .as_array()
                    .and_then(|c| c.last())
                    .is_some_and(|s| s["scope"] == "local");
                !(local && strv(e, "kind").starts_with("mutation."))
            })
            .map(|e| strv(e, "kind"))
            .collect();
        let contract = if request.is_some() {
            &Value::Null
        } else {
            &self.config["contracts"][name]
        };
        let (properties, conflicts) = properties(&kinds, contract);
        let mut result = json!({"name":name,"effects":events,"properties":properties,"possible_conflicts":conflicts,"truncated":truncated,"cached":false,"scope":"Syntax only. Chains inferred from paths and spelling. No proof of reachability, purity, atomicity or repeat safety."});
        if repeats_omitted > 0 {
            result["repeated_paths_omitted"] = json!(repeats_omitted);
        }
        // A lockfile alone cannot detect an in-place package edit or a pnpm
        // symlink change. Re-resolve on demand and share immutable units only.
        if libraries.attempted {
            libraries.attach(&mut result)?;
            return Ok(result);
        }
        if file.is_some() || trace.is_some() {
            return Ok(result);
        }
        self.c
            .execute("DELETE FROM deps WHERE root=? AND name=?", p)?;
        for dep in deps {
            self.c.execute(
                "INSERT INTO deps VALUES(?,?,?)",
                params![self.root, name, dep],
            )?;
        }
        self.c.execute(
            "INSERT OR REPLACE INTO memo VALUES(?,?,?)",
            params![self.root, name, result.to_string()],
        )?;
        self.c.execute("DELETE FROM memo WHERE root=?1 AND rowid NOT IN (SELECT rowid FROM memo WHERE root=?1 ORDER BY rowid DESC LIMIT 256)",[self.root])?;
        self.c.execute(
            "DELETE FROM deps WHERE root=?1 AND name NOT IN (SELECT name FROM memo WHERE root=?1)",
            [self.root],
        )?;
        Ok(result)
    }
}
/// Risks that the observed effect kinds suggest, compared with the contract.
pub(crate) fn properties(kinds: &BTreeSet<&str>, contract: &Value) -> (Value, Vec<&'static str>) {
    let has = |names: &[&str]| names.iter().any(|n| kinds.contains(n));
    let writes = kinds.iter().any(|k| k.starts_with("mutation."));
    let outside = &[
        "db.read",
        "db.write",
        "error",
        "event",
        "fs.read",
        "fs.write",
        "navigation",
        "network",
        "process",
        "random",
        "storage.read",
        "storage.write",
        "time",
        "timer",
    ];
    let mut conflicts = vec![];
    let mut properties = json!({});
    for (property, reason) in [
        (
            "purity",
            match writes || outside.iter().any(|k| *k != "error" && kinds.contains(k)) {
                true => Some("possible observable effect or mutation"),
                false => has(&["error"]).then_some("can throw"),
            },
        ),
        (
            "determinism",
            has(&[
                "time",
                "random",
                "network",
                "fs.read",
                "db.read",
                "storage.read",
            ])
            .then_some("depends on external state"),
        ),
        (
            "idempotence",
            has(&["mutation.increment", "mutation.compound", "event"])
                .then_some("repetition may accumulate or emit again"),
        ),
        (
            "transactions",
            has(&["transaction"]).then_some("transaction API present; coverage unverified"),
        ),
        (
            "invariants",
            has(&["invariant.check"])
                .then_some("assertion present; enforcement depends on runtime and control flow"),
        ),
    ] {
        let claim = &contract[property];
        let conflict =
            !matches!(property, "transactions" | "invariants") && claim == true && reason.is_some();
        if conflict {
            conflicts.push(property)
        }
        properties[property] = json!({"evidence":if !claim.is_null(){"declared"}else if reason.is_some(){"inferred"}else{"unknown"},"declared":claim,"risk":reason,"possible_conflict":conflict});
    }
    (properties, conflicts)
}
pub(crate) fn key(d: &Value) -> String {
    format!("{}@{}:{}", strv(d, "name"), d["line"], d["column"])
}
pub(crate) fn model(expr: &str) -> Option<&'static str> {
    Some(match expr {
        "db.query" | "db.select" | "db.find" | "db.read" | "db.get" => "db.read",
        "db.save" | "db.insert" | "db.update" | "db.delete" | "db.write" | "db.increment" => {
            "db.write"
        }
        "db.transaction" | "db.begin" => "transaction",
        "emit" | "bus.emit" | "events.emit" | "publish" | "bus.publish" => "event",
        _ => return None,
    })
}
