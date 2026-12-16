use crate::*;
use rusqlite::{params, Connection};
use std::collections::{BTreeSet, VecDeque};

pub struct Graph<'a> {
    pub modules: &'a [languages::Language],
    pub c: &'a Connection,
    pub root: &'a str,
    pub config: Value,
    pub paths: bindings::Paths,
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
        let mut rows = Vec::new();
        self.visit_rows(kind, name, scope, Some(limit), |row| {
            rows.push(row);
            Ok(true)
        })?;
        Ok(rows)
    }

    // When candidates can be discarded or expanded, let the visitor stop at
    // the first extra output row instead of limiting the input candidates.
    fn visit_rows(
        &self,
        kind: &str,
        name: &str,
        scope: Option<(&str, &str)>,
        limit: Option<usize>,
        mut visit: impl FnMut(Value) -> Result<bool>,
    ) -> Result<()> {
        let mut sql=String::from("SELECT path,line,col,name,owner,detail FROM facts t JOIN blobs b ON b.seq=t.blob JOIN files f ON f.blob=b.id WHERE f.root=?1 AND kind=?2");
        if !name.is_empty() {
            sql.push_str(" AND name=?3")
        } else {
            sql.push_str(" AND ?3=''")
        }
        if scope.is_some_and(|(_, owner)| owner.is_empty()) {
            sql.push_str(" AND path=?4 AND ?5=''")
        } else if scope.is_some() {
            sql.push_str(" AND path=?4 AND owner=?5 AND kind!='references'")
        } else {
            sql.push_str(" AND ?4='' AND ?5=''")
        }
        sql.push_str(" ORDER BY path,line,col LIMIT ?6");
        let (path, owner) = scope.unwrap_or_default();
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
            if !visit(row?)? {
                break;
            }
        }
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

    fn indexed_module(&self, candidate: &str) -> Result<Option<String>> {
        let mut stmt = self
            .c
            .prepare_cached("SELECT 1 FROM files WHERE root=? AND path=?")?;
        let mut found = None;
        for path in bindings::files(candidate) {
            if stmt.exists(params![self.root, path])? {
                if found.is_some() {
                    return Ok(None);
                }
                found = Some(path);
            }
        }
        Ok(found)
    }

    fn local_import(&self, site: &Value, module: &str) -> Result<Option<String>> {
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
                candidates.pop_first()
            } else {
                None
            });
        }
        let mut targets = BTreeSet::new();
        for candidate in self.paths.candidates(strv(site, "path"), module) {
            let Some(file) = self.indexed_module(&candidate)? else {
                continue;
            };
            let mut paths = vec![file.clone()];
            let stars = self.rows("reexport", "*", Some((&file, "<module>")), 65)?;
            if stars.len() > 64 {
                return Ok(None);
            }
            for row in stars {
                let spec = strv(&row, "detail");
                if spec.starts_with('.') {
                    if let Some(base) = bindings::relative(&file, spec) {
                        if let Some(path) = self.indexed_module(&base)? {
                            paths.push(path);
                        }
                    }
                }
            }
            for path in paths {
                match self
                    .rows("definitions", name, Some((&path, "<module>")), 2)?
                    .len()
                {
                    1 => {
                        targets.insert(path);
                    }
                    0 => {}
                    _ => return Ok(None),
                }
            }
        }
        Ok(if targets.len() == 1 {
            targets.pop_first()
        } else {
            None
        })
    }

    fn callers(&self, name: &str, limit: usize) -> Result<Vec<Value>> {
        let mut rows = self.rows("calls", name, None, limit)?;
        if rows.len() < limit {
            self.visit_rows("imported", name, None, None, |site| {
                if self.local_import(&site, &self.module(&site)?)?.is_some() {
                    rows.push(site);
                }
                Ok(rows.len() < limit)
            })?;
        }
        Ok(rows)
    }

    pub fn query(&self, q: &Value, limit: usize) -> Result<Value> {
        let op = strv(q, "op");
        let name = strv(q, "name");
        let file = strv(q, "file");
        let file = if file.is_empty() {
            None
        } else {
            ensure!(
                matches!(
                    op,
                    "definitions"
                        | "path"
                        | "explain"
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
        let mut rows = vec![];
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
            "callers" => rows = self.callers(name, limit + 1)?,
            "callees" => {
                self.visit_rows("definitions", name, None, None, |d| {
                    for kind in ["calls", "imported"] {
                        rows.extend(self.rows(
                            kind,
                            "",
                            Some((strv(&d, "path"), &key(&d))),
                            limit + 1 - rows.len(),
                        )?);
                        if rows.len() > limit {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })?;
            }
            "impact" => {
                let mut queue = VecDeque::from([name.to_string()]);
                let mut seen = BTreeSet::new();
                while let Some(n) = queue.pop_front() {
                    if !seen.insert(n.clone()) {
                        continue;
                    }
                    for row in self.callers(&n, limit + 1)? {
                        queue.push_back(strv(&row, "owner").split('@').next().unwrap().into());
                        rows.push(row);
                    }
                    if rows.len() > limit {
                        break;
                    }
                }
            }
            "path" | "explain" => return self.trace(q, file, limit),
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
        while let Some((symbol, mut chain, bound)) = queue.pop_front() {
            if expanded.len() >= 256 || events.len() >= 256 || chain.len() > 32 {
                truncated = true;
                break;
            }
            deps.insert(symbol.clone());
            let module = project_only && symbol == "<module>" && chain.is_empty();
            let defs = if module {
                vec![json!({"path":bound,"name":symbol})]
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
            if !expanded.insert((symbol.clone(), strv(d, "path").to_owned())) {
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
            for kind in [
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
                        truncated = true;
                        break;
                    }
                    let target = strv(&site, "name");
                    let expr = strv(&site, "detail");
                    let mut path = chain.clone();
                    path.push(json!({"from":symbol,"via":expr,"path":site["path"],"line":site["line"],"column":site["column"]}));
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
                        if registry.apply(&matches, &site, &self.paths, &path, &mut events)? {
                            continue;
                        }
                    }
                    let mut destination = None;
                    if kind == "imported" {
                        deps.insert("<module-paths>".into());
                        let module = self.module(&site)?;
                        destination = self.local_import(&site, &module)?;
                        if destination.is_none() {
                            let file = strv(d, "path");
                            if project_only
                                || languages::for_path(self.modules, file)
                                    .is_none_or(|m| m.package.meta.resolver != "node")
                            {
                                events.push(json!({"kind":"unresolved","chain":path,"evidence":"unknown","reason":"unresolved language import"}));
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
        let has = |names: &[&str]| events.iter().any(|e| names.contains(&strv(e, "kind")));
        let contract = if request.is_some() {
            &Value::Null
        } else {
            &self.config["contracts"][name]
        };
        let mut conflicts = vec![];
        let mut properties = json!({});
        for (property, reason) in [
            (
                "purity",
                if has(&[
                    "db.write",
                    "network",
                    "fs.write",
                    "event",
                    "mutation.increment",
                    "mutation.assign",
                    "mutation.compound",
                    "db.read",
                    "fs.read",
                    "time",
                    "random",
                    "error",
                ]) {
                    Some("possible observable effect or local mutation")
                } else {
                    None
                },
            ),
            (
                "determinism",
                if has(&["time", "random", "network", "fs.read", "db.read"]) {
                    Some("depends on external state")
                } else {
                    None
                },
            ),
            (
                "idempotence",
                if has(&["mutation.increment", "mutation.compound", "event"]) {
                    Some("repetition may accumulate or emit again")
                } else {
                    None
                },
            ),
            (
                "transactions",
                if has(&["transaction"]) {
                    Some("transaction API present; coverage unverified")
                } else {
                    None
                },
            ),
            (
                "invariants",
                if has(&["invariant.check"]) {
                    Some("assertion present; enforcement depends on runtime and control flow")
                } else {
                    None
                },
            ),
        ] {
            let claim = &contract[property];
            let conflict = !matches!(property, "transactions" | "invariants")
                && claim == true
                && reason.is_some();
            if conflict {
                conflicts.push(property)
            }
            properties[property] = json!({"evidence":if !claim.is_null(){"declared"}else if reason.is_some(){"inferred"}else{"unknown"},"declared":claim,"risk":reason,"possible_conflict":conflict});
        }
        let mut result = json!({"name":name,"effects":events,"properties":properties,"possible_conflicts":conflicts,"truncated":truncated,"cached":false,"scope":"Syntax only. Chains inferred from paths and spelling. No proof of reachability, purity, atomicity or repeat safety."});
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
