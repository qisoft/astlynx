//! Task-oriented projections over a single graph snapshot.
use crate::*;
use std::collections::BTreeSet;
mod compare;
pub(crate) mod edge;
mod text;
mod texts;
pub use text::render;

pub(crate) const PROPERTIES: &[&str] = &[
    "purity",
    "determinism",
    "idempotence",
    "transactions",
    "invariants",
];
const FIELDS: &[&str] = &[
    "signature",
    "type",
    "location",
    "source",
    "sequence",
    "inputs",
    "uses",
    "tests",
    "callers",
    "callees",
    "impact",
    "references",
    "effects",
    "mutations",
    "throws",
    "unknowns",
    "paths",
    "properties",
    "purity",
    "determinism",
    "idempotence",
    "transactions",
    "invariants",
    "state",
    "reads",
    "writes",
    "dependencies",
];
/// Sections that need a parsed body. JavaScript and TypeScript only.
const PARSED: &[&str] = &["source", "sequence", "inputs", "uses"];
/// Name, sections for JavaScript and TypeScript, sections for other languages.
const PRESETS: &[(&str, &str, &str)] = &[
    (
        "understand",
        "source,sequence,inputs,uses",
        "signature,callees,callers,effects,properties",
    ),
    (
        "retry",
        "source,sequence,idempotence,transactions",
        "signature,effects,idempotence,transactions",
    ),
    (
        "cache",
        "source,inputs,purity,determinism",
        "signature,effects,purity,determinism",
    ),
    (
        "parallelize",
        "source,sequence,inputs,transactions",
        "signature,effects,transactions",
    ),
    (
        "refactor",
        "source,uses,impact,tests,invariants",
        "signature,callers,callees,impact,invariants",
    ),
    (
        "test",
        "source,sequence,inputs,determinism",
        "signature,callees,effects,determinism",
    ),
    (
        "remove",
        "source,uses,impact,tests",
        "signature,callers,references,impact",
    ),
    (
        "debug",
        "source,paths,properties",
        "signature,paths,properties",
    ),
    ("state", "source,state", "signature,state"),
];
pub(crate) const MAX_BATCH: usize = 8;

pub fn schema(fields: &mut Value) {
    fields["intent"] = json!({"type":"string","enum":PRESETS.iter().map(|p|p.0).collect::<Vec<_>>(),"description":"Inspect preset. Defaults to understand. Use state for fields or variables."});
    fields["select"] = json!({"type":"array","items":{"type":"string","enum":FIELDS},"minItems":1,"uniqueItems":true,"description":"Explicit inspect sections instead of an intent. Omit unneeded sections to skip their queries. coverage names what was not checked."});
    fields["owner"] = json!({"type":"string","description":"Class or object that holds the inspected member. Owner.member in name means the same."});
    fields["compare"] = json!({"type":"string","pattern":"^R[0-9a-f]{16}$","description":"For inspect. Compare a saved card with the current source after an edit. Returns changed facts, rebinding status and affected tests. Read-only."});
}

/// Bare name and owner of an inspect target.
fn target(q: &Value) -> (&str, Option<&str>) {
    let name = strv(q, "name");
    match (q["owner"].as_str(), name.rsplit_once('.')) {
        (Some(owner), _) => (name, Some(owner)),
        (None, Some((owner, member))) if !owner.is_empty() && !member.is_empty() => {
            (member, Some(owner.rsplit('.').next().unwrap()))
        }
        _ => (name, None),
    }
}

fn selection(q: &Value, parsed: bool) -> Result<BTreeSet<&str>> {
    if let Some(fields) = q.get("select") {
        ensure!(q.get("intent").is_none(), "choose select or intent");
        let fields = fields.as_array().context("select must be an array")?;
        ensure!(!fields.is_empty(), "select cannot be empty");
        let mut selected = BTreeSet::new();
        for field in fields {
            let name = field.as_str().context("select expects field names")?;
            ensure!(
                FIELDS.contains(&name) && selected.insert(name),
                "unknown or duplicate inspect field: {name}"
            );
        }
        Ok(selected)
    } else {
        let intent = q.get("intent").map_or(Some("understand"), Value::as_str);
        let preset = PRESETS
            .iter()
            .find(|p| Some(p.0) == intent)
            .context("unknown inspect intent")?;
        Ok(if parsed { preset.1 } else { preset.2 }
            .split(',')
            .collect())
    }
}

pub(crate) fn validate(q: &Value) -> Result<()> {
    if q["op"] != "inspect" {
        ensure!(
            ["intent", "select", "owner", "compare"]
                .iter()
                .all(|k| q.get(k).is_none()),
            "intent, select, owner and compare require inspect"
        );
        return Ok(());
    }
    for key in q.as_object().unwrap().keys() {
        ensure!(
            matches!(
                key.as_str(),
                "root"
                    | "op"
                    | "name"
                    | "owner"
                    | "file"
                    | "line"
                    | "column"
                    | "format"
                    | "limit"
                    | "intent"
                    | "select"
                    | "handle"
                    | "item"
                    | "compare"
                    | "save_result"
                    | "watch"
                    | "verify_lsp"
                    | "reuse_lsp"
                    | "provider"
            ),
            "unsupported inspect field {key}"
        );
    }
    ensure!(
        ["file", "owner"].iter().all(|k| q
            .get(k)
            .is_none_or(|f| f.as_str().is_some_and(|s| !s.is_empty()))),
        "inspect file and owner must be nonempty"
    );
    ensure!(
        q.get("limit")
            .is_none_or(|n| n.as_u64().is_some_and(|i| (1..=500).contains(&i))),
        "limit must be 1..500"
    );
    ensure!(
        ["line", "column"]
            .iter()
            .all(|k| q.get(k).is_none_or(|n| n.as_u64().is_some_and(|i| i > 0))),
        "line and column are 1-based"
    );
    ensure!(
        q.get("line").is_none() || q.get("file").is_some(),
        "a position requires file"
    );
    ensure!(
        q.get("column").is_none() || q.get("line").is_some(),
        "column requires line"
    );
    ensure!(
        q.get("format")
            .is_none_or(|f| matches!(f.as_str(), Some("text" | "json" | "agent"))),
        "unknown inspect format"
    );
    ensure!(
        q.get("handle").is_none() || q["save_result"] != true,
        "cannot save a handle again"
    );
    ensure!(
        q.get("compare").is_none()
            || ["handle", "save_result", "select", "intent", "verify_lsp"]
                .iter()
                .all(|k| q.get(k).is_none()),
        "compare accepts only an optional target and limit"
    );
    ensure!(
        q.get("verify_lsp").is_none_or(Value::is_boolean),
        "expected boolean verify_lsp"
    );
    ensure!(
        q["verify_lsp"] == true || q.get("provider").is_none(),
        "provider requires verify_lsp"
    );
    ensure!(
        q["verify_lsp"] != true || q["save_result"] != true,
        "save the card without verify_lsp"
    );
    selection(q, true)?;
    Ok(())
}

/// A class or function may merge with interfaces of the same name in its file.
/// Keep the declaration that has code and return the others.
fn merged(defs: &mut Vec<Value>) -> Vec<Value> {
    let typed = |d: &Value| {
        strv(d, "detail")
            .split_whitespace()
            .any(|w| matches!(w, "interface" | "type" | "namespace"))
    };
    let code = defs.iter().filter(|d| !typed(d)).count();
    let together = defs
        .windows(2)
        .all(|w| w[0]["path"] == w[1]["path"] && w[0]["owner"] == w[1]["owner"]);
    if defs.len() < 2 || code != 1 || !together {
        return vec![];
    }
    let (types, rest) = std::mem::take(defs).into_iter().partition(typed);
    *defs = rest;
    types.iter().map(loc).collect()
}

fn loc(site: &Value) -> Value {
    json!({"path":site["path"],"line":site["line"],"column":site["column"]})
}

fn summarize(event: &Value) -> Value {
    let chain = event["chain"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let site = event
        .get("site")
        .or_else(|| chain.last())
        .unwrap_or(&Value::Null);
    let mut result = json!({"kind":event["kind"],"evidence":event["evidence"],"site":loc(site),"direct":event["direct"]});
    if let Some(expr) = site.get("via") {
        result["via"] = expr.clone()
    }
    if let Some(name) = site.get("from") {
        result["owner"] = name.clone()
    }
    if event["evidence"] == "unknown" {
        result["reason"] = event["reason"].clone()
    }
    for key in ["target", "scope"] {
        if let Some(value) = site.get(key) {
            result[key] = value.clone()
        }
    }
    for key in ["condition", "timing"] {
        if let Some(step) = chain.iter().find(|s| s.get(key).is_some()) {
            result[key] = step[key].clone();
            if step != site {
                result[format!("{key}_at")] = loc(step)
            }
        }
    }
    result
}

pub(crate) fn section(v: &mut Value, key: &str, mut rows: Vec<Value>, more: bool, limit: usize) {
    let count = rows.len();
    rows.truncate(limit);
    if more || count > limit {
        v["output_limited"] = json!(true)
    }
    if more {
        v["incomplete"] = json!(true)
    }
    v[key] = json!({"items":rows,"observed":count,"more":more||count>limit});
}

impl graph::Graph<'_> {
    /// Declarations that match a name and an optional owner or position.
    fn declarations(
        &self,
        q: &Value,
        file: Option<&str>,
        fields: bool,
    ) -> Result<(Vec<Value>, bool, bool)> {
        const WINDOW: usize = 256;
        let (name, owner) = target(q);
        let scope = file.map(|p| (p, ""));
        let pool = flow::Pool::new();
        let mut lookup = flow::card::Lookup::new(self, &pool);
        let mut texts = texts::Texts::default();
        // The filters apply before the window, so no match is lost behind it.
        let mut matching = |kind: &str,
                            scope: Option<(&str, &str)>,
                            known: Option<&[Value]>|
         -> Result<(Vec<Value>, bool)> {
            let mut rows = vec![];
            self.visit_rows(kind, name, scope, None, None, |row| {
                let here = |key: &str| q.get(key).is_none_or(|n| row[key] == *n);
                if !here("line") || !here("column") {
                    return Ok(true);
                }
                if let Some(known) = known {
                    if row["detail"] != "property_identifier"
                        || !self.parsed(&row)
                        || !texts.written(self, &row)?
                    {
                        return Ok(true);
                    }
                    let Some((line, column)) = lookup.literal(&row)? else {
                        return Ok(true);
                    };
                    // A named function expression is a declaration already.
                    let at = &row["path"];
                    let listed =
                        |d: &Value| d["path"] == *at && d["line"] == line && d["column"] == column;
                    if known.iter().any(listed) {
                        return Ok(true);
                    }
                }
                if let Some(owner) = owner {
                    if self.holder(&mut lookup, &row)? != owner {
                        return Ok(true);
                    }
                }
                if known.is_none()
                    && kind == "references"
                    && !(self.parsed(&row) && lookup.assigned(&row)?)
                {
                    return Ok(true);
                }
                rows.push(row);
                Ok(rows.len() <= WINDOW)
            })?;
            let more = rows.len() > WINDOW;
            rows.truncate(WINDOW);
            Ok((rows, more))
        };
        let (mut rows, mut more) = matching("definitions", scope, None)?;
        let mut field = rows.is_empty();
        // Any file can assign another function of this name to a property. That
        // matters only as long as one declaration seems to be the answer.
        let mut own = rows.clone();
        merged(&mut own);
        if own.len() == 1 {
            let (extra, cut) = matching("references", scope, Some(&rows))?;
            rows.extend(extra);
            more |= cut;
        }
        if field {
            // Functions assigned to a property are not declarations in the
            // index. Their names are references.
            (rows, more) = matching("references", scope, None)?;
            field = rows.is_empty();
        }
        if field || fields {
            let (extra, cut) = matching("field", scope, None)?;
            rows.extend(extra);
            more |= cut;
        }
        Ok((rows, field, more || lookup.limited() || texts.limited))
    }

    /// Name of the class or object literal around a declaration.
    fn holder(&self, lookup: &mut flow::card::Lookup, row: &Value) -> Result<String> {
        let owner = strv(row, "owner").split('@').next().unwrap();
        if owner == "<module>" && self.parsed(row) {
            if let Some(name) = lookup.holder(row)? {
                return Ok(name);
            }
        }
        Ok(owner.to_owned())
    }

    fn holder_of(&self, row: &Value) -> Result<String> {
        let pool = flow::Pool::new();
        let mut lookup = flow::card::Lookup::new(self, &pool);
        self.holder(&mut lookup, row)
    }

    /// The index does not hold every fact of the file.
    fn partial(&self, path: &str) -> Result<bool> {
        for kind in ["coverage", "diagnostics"] {
            if !self.rows(kind, "", Some((path, "")), 1)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn parsed(&self, row: &Value) -> bool {
        languages::for_path(self.modules, strv(row, "path"))
            .is_some_and(|m| m.family() == "ecmascript")
    }

    pub(crate) fn inspect(&self, q: &Value, file: Option<String>, limit: usize) -> Result<Value> {
        let (name, _) = target(q);
        let explicit = q.get("select").is_some() || q.get("intent").is_some();
        let selected = selection(q, true)?;
        let wants_state = ["state", "reads", "writes"]
            .iter()
            .any(|k| selected.contains(k));
        let (mut defs, field, more) = self.declarations(q, file.as_deref(), wants_state)?;
        let also = merged(&mut defs);
        let mut v = json!({"name":name,"evidence":"inferred","incomplete":false,"output_limited":false,"status":"resolved"});
        if defs.len() != 1 {
            v["status"] = json!(if defs.is_empty() {
                "unresolved"
            } else {
                "ambiguous"
            });
            v["incomplete"] = json!(true);
            let mut rows = vec![];
            let pool = flow::Pool::new();
            let mut lookup = flow::card::Lookup::new(self, &pool);
            for d in defs.iter().take(limit.max(12)) {
                let mut row = loc(d);
                row["owner"] = json!(self.holder(&mut lookup, d)?);
                row["detail"] = d["detail"].clone();
                rows.push(row);
            }
            let hidden = defs.len() > rows.len();
            section(&mut v, "candidates", rows, more, limit);
            v["candidates"]["observed"] = json!(defs.len());
            v["candidates"]["more"] = json!(more || hidden || defs.len() > limit);
            return Ok(v);
        }
        let parsed = self.parsed(&defs[0]);
        let mut fields = if parsed {
            selected
        } else {
            selection(q, false)?
        };
        if field && !explicit {
            fields = if parsed {
                BTreeSet::from(["source", "state"])
            } else {
                BTreeSet::from(["signature", "state"])
            };
        }
        if more {
            v["incomplete"] = json!(true);
            v["selection"] =
                json!("not every file was searched, another declaration may have this name");
        }
        let d = &defs[0];
        let path = strv(d, "path");
        v["location"] = loc(d);
        if !also.is_empty() {
            v["also_declared"] = json!(also);
        }
        if fields.contains("signature") {
            v["signature"] = d["detail"].clone();
            if strv(d, "detail").chars().count() >= parser::DETAIL_LIMIT {
                v["output_limited"] = json!(true)
            }
        }
        if fields.contains("type") {
            v["type"] = self
                .rows("types", name, Some((path, "")), 500)?
                .into_iter()
                .find(|r| r["line"] == d["line"] && r["column"] == d["column"])
                .map_or(Value::Null, |r| r["detail"].clone());
        }
        if q["save_result"] == true {
            ensure!(!field, "field handles are unsupported");
            let mut row = d.clone();
            row["snapshot"] = self.snapshot(d)?;
            v["items"] = json!([row]);
        }
        if self.partial(path)? {
            v["incomplete"] = json!(true);
            v["partial_extraction"] = json!(true);
        }
        if parsed && !field && strv(d, "owner") == "<module>" {
            // A class puts its own name here.
            if let Some(owner) = Some(self.holder_of(d)?).filter(|o| o != "<module>") {
                v["owner"] = json!(owner);
            }
        }
        let flow = parsed && {
            let edge = q.get("edge").filter(|e| e.is_object());
            let options = flow::card::Options {
                limit,
                narrow: q.get("select").is_some(),
                edge,
            };
            flow::card::card(self, d, &fields, &options, &mut v)?
        };
        if !flow {
            for key in PARSED.iter().filter(|k| fields.contains(*k)) {
                v["coverage"][key] = json!("unavailable for this language or declaration");
            }
        }
        if fields.contains("tests") {
            let (rows, more) = self.tests(d)?;
            section(&mut v, "tests", rows, more, limit);
        }
        for key in ["callers", "callees", "impact", "references"] {
            let dependencies = key == "callees" && fields.contains("dependencies");
            if !fields.contains(key) && !dependencies {
                continue;
            }
            if field && key != "references" {
                v["incomplete"] = json!(true);
                v["warning"] =
                    json!("Field access is lexical. Use intent state for read/write candidates.");
                continue;
            }
            if key != "references" {
                // The index has no calls of or from a function that is only
                // assigned.
                let known = self.rows("definitions", name, Some((path, "")), 500)?;
                if !known.iter().any(|r| loc(r) == loc(d)) {
                    v["incomplete"] = json!(true);
                    v["warning"] = json!("The index does not know the calls of an assigned function. Use intent effects or paths for what it calls, and references for its callers.");
                    continue;
                }
            }
            let mut query = json!({"op":key,"name":name});
            if key != "references" {
                query["file"] = json!(path);
                query["line"] = d["line"].clone();
                query["column"] = d["column"].clone();
            }
            if key == "impact" {
                query["depth"] = json!(2)
            }
            let mut data = self.query(&query, 500)?;
            let rows: Vec<Value> = data["items"]
                .take()
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    let mut row = loc(item);
                    for k in ["owner", "name", "match", "depth", "parent", "detail"] {
                        if let Some(value) = item.get(k) {
                            if k != "detail" || value != name {
                                row[k] = value.clone()
                            }
                        }
                    }
                    if let Some(target) = item.get("target") {
                        row["definition"] = loc(target)
                    }
                    row
                })
                .collect();
            if dependencies {
                let mut names = BTreeSet::new();
                let unique = rows
                    .iter()
                    .filter(|r| {
                        names.insert((
                            r["definition"].to_string(),
                            r["detail"].to_string(),
                            r["name"].to_string(),
                        ))
                    })
                    .cloned()
                    .collect();
                section(
                    &mut v,
                    "dependencies",
                    unique,
                    data["truncated"] == true,
                    limit,
                );
            }
            if fields.contains(key) {
                section(&mut v, key, rows, data["truncated"] == true, limit);
            }
            if key == "references" {
                v[key]["basis"] = json!("spelling candidates across the project")
            }
        }
        if flow {
            return Ok(v);
        }
        if wants_state || fields.contains("state") {
            self.state(&mut v, d, limit, &fields)?
        }
        if fields.iter().any(|key| {
            matches!(
                *key,
                "effects" | "throws" | "mutations" | "unknowns" | "paths" | "properties"
            ) || PROPERTIES.contains(key)
        }) {
            if field {
                v["incomplete"] = json!(true);
                v["warning"] =
                    json!("Field access is lexical. Use intent state for read/write candidates.");
                return Ok(v);
            }
            let trace = self.trace(
                &json!({"op":"explain","name":name}),
                Some(path.to_owned()),
                Some(d),
                500,
            )?;
            if trace["incomplete"] == true || trace["output_limited"] == true {
                v["incomplete"] = json!(true)
            }
            v["truncated"] = trace["truncated"].clone();
            let events = trace["effects"].as_array().context("missing effects")?;
            v["unknown_count"] =
                json!(events.iter().filter(|e| e["evidence"] == "unknown").count());
            v["possible_conflicts"] = trace["possible_conflicts"].clone();
            for prop in PROPERTIES {
                if fields.contains("properties") || fields.contains(prop) {
                    let p = &trace["properties"][prop];
                    let mut summary = json!({"evidence":p["evidence"]});
                    for k in ["risk", "declared"] {
                        if !p[k].is_null() {
                            summary[k] = p[k].clone()
                        }
                    }
                    v["properties"][prop] = summary;
                }
            }
            for key in ["effects", "throws", "mutations", "unknowns", "paths"] {
                if !fields.contains(key) {
                    continue;
                }
                let mut rows: Vec<_> = events
                    .iter()
                    .filter(|e| match key {
                        "throws" => e["kind"] == "error",
                        "mutations" => strv(e, "kind").starts_with("mutation."),
                        "unknowns" => e["evidence"] == "unknown" || e["kind"] == "cycle",
                        _ => true,
                    })
                    .map(|e| {
                        if key == "paths" {
                            e.clone()
                        } else {
                            summarize(e)
                        }
                    })
                    .collect();
                if key == "effects" {
                    rows.sort_by_key(|r| (r["scope"] == "local", r["evidence"] == "unknown"))
                }
                section(&mut v, key, rows, trace["output_limited"] == true, limit);
            }
        }
        Ok(v)
    }
}

impl graph::Graph<'_> {
    /// Test files that reach a declaration through known call sites.
    fn tests(&self, d: &Value) -> Result<(Vec<Value>, bool)> {
        let (rows, extra, more) = graph::edges::Edges::new(self).changed_sites(d, 200)?;
        let found: BTreeSet<_> = rows
            .iter()
            .chain(&extra)
            .filter(|r| changes::test_path(strv(r, "path")))
            .map(|r| {
                let owner = strv(r, "owner").split('@').next().unwrap();
                (strv(r, "path").to_owned(), owner.to_owned())
            })
            .collect();
        Ok((
            found
                .into_iter()
                .map(|(path, owner)| json!({"path":path,"owner":owner}))
                .collect(),
            more,
        ))
    }

    fn state(&self, v: &mut Value, d: &Value, limit: usize, fields: &BTreeSet<&str>) -> Result<()> {
        // Candidate references, never claims about the identity of two objects.
        let name = strv(d, "name");
        let mut refs = self.rows("references", name, None, 501)?;
        let more = refs.len() > 500;
        refs.truncate(500);
        refs.retain(|r| loc(r) != loc(d));
        let mut budget = 8 << 20;
        let mut trees = std::collections::BTreeMap::new();
        let mut rows = vec![];
        for r in &refs {
            let path = strv(r, "path");
            if !trees.contains_key(path) && trees.len() < 64 {
                let lang =
                    languages::for_path(self.modules, path).filter(|m| m.family() == "ecmascript");
                if let Some(lang) = lang {
                    let blob: String = self.c.query_row(
                        "SELECT blob FROM files WHERE root=? AND path=?",
                        [self.root, path],
                        |row| row.get(0),
                    )?;
                    if let Ok(source) =
                        context::read(Path::new(self.root), path, &blob, &mut budget)
                    {
                        trees.insert(path, lang.tree(&source)?);
                    }
                }
            }
            let mut row = loc(r);
            row["owner"] = r["owner"].clone();
            let access = trees
                .get(path)
                .and_then(|tree| {
                    let p = tree_sitter::Point::new(
                        r["line"].as_u64()? as usize - 1,
                        r["column"].as_u64()? as usize - 1,
                    );
                    let node = tree.root_node().named_descendant_for_point_range(p, p)?;
                    Some(access_kind(node))
                })
                .unwrap_or("unknown");
            if access == "unknown" {
                v["incomplete"] = json!(true)
            }
            row["access"] = json!(access);
            rows.push(row);
        }
        for key in ["reads", "writes", "state"] {
            if !fields.contains(key) {
                continue;
            }
            let selected = rows
                .iter()
                .filter(|r| match key {
                    "reads" => matches!(strv(r, "access"), "read" | "read_write" | "unknown"),
                    "writes" => {
                        matches!(
                            strv(r, "access"),
                            "write" | "read_write" | "delete" | "unknown"
                        )
                    }
                    _ => true,
                })
                .cloned()
                .collect();
            section(v, key, selected, more, limit);
            v[key]["basis"] = json!("spelling candidates, object identity and aliases unverified");
        }
        Ok(())
    }
}

fn access_kind(mut node: tree_sitter::Node) -> &'static str {
    while let Some(p) = node.parent() {
        let is = |key: &str| p.child_by_field_name(key) == Some(node);
        match p.kind() {
            "member_expression" if is("property") => node = p,
            "assignment_expression" if is("left") => return "write",
            "unary_expression" if p.child(0).is_some_and(|op| op.kind() == "delete") => {
                return "delete"
            }
            "augmented_assignment_expression" if is("left") => return "read_write",
            "update_expression" => return "read_write",
            "public_field_definition" | "field_definition" | "variable_declarator"
                if is("name") || is("property") =>
            {
                return "declaration"
            }
            "parenthesized_expression" => node = p,
            _ => return "read",
        }
    }
    "unknown"
}
