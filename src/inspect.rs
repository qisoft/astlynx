//! Task-oriented projections over a single graph snapshot.
use crate::*;
use std::collections::BTreeSet;

const PROPERTIES: &[&str] = &[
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
const PRESETS: &[(&str, &str)] = &[
    ("understand", "signature,callees,callers,effects,properties"),
    ("retry", "signature,effects,idempotence,transactions"),
    ("cache", "signature,effects,purity,determinism"),
    ("parallelize", "signature,effects,transactions"),
    ("refactor", "signature,callers,callees,impact,invariants"),
    ("test", "signature,callees,effects,determinism"),
    ("remove", "signature,callers,references,impact"),
    ("debug", "signature,paths,properties"),
    ("state", "signature,state"),
];

pub fn schema(fields: &mut Value) {
    fields["intent"] = json!({"type":"string","enum":PRESETS.iter().map(|p|p.0).collect::<Vec<_>>(),"description":"Inspect preset. Defaults to understand. Use state for fields or variables."});
    fields["select"] = json!({"type":"array","items":{"type":"string","enum":FIELDS},"minItems":1,"uniqueItems":true,"description":"Explicit inspect sections instead of an intent. Omit unneeded sections to skip their queries."});
}

fn selection(q: &Value) -> Result<BTreeSet<&str>> {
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
        Ok(preset.1.split(',').collect())
    }
}

pub(crate) fn validate(q: &Value) -> Result<()> {
    if q["op"] != "inspect" {
        ensure!(
            q.get("intent").is_none() && q.get("select").is_none(),
            "intent and select require inspect"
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
                    | "file"
                    | "format"
                    | "limit"
                    | "intent"
                    | "select"
                    | "handle"
                    | "item"
                    | "save_result"
                    | "watch"
            ),
            "unsupported inspect field {key}"
        );
    }
    ensure!(
        q.get("file")
            .is_none_or(|f| f.as_str().is_some_and(|s| !s.is_empty())),
        "inspect file required"
    );
    ensure!(
        q.get("limit")
            .is_none_or(|n| n.as_u64().is_some_and(|i| (1..=500).contains(&i))),
        "limit must be 1..500"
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
    selection(q)?;
    Ok(())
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

fn section(v: &mut Value, key: &str, mut rows: Vec<Value>, more: bool, limit: usize) {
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
    pub(crate) fn inspect(&self, q: &Value, file: Option<String>, limit: usize) -> Result<Value> {
        let mut fields = selection(q)?;
        let name = strv(q, "name");
        let scope = file.as_deref().map(|p| (p, ""));
        let mut defs = self.rows("definitions", name, scope, limit + 1)?;
        let field = defs.is_empty();
        let wants_state = ["state", "reads", "writes"]
            .iter()
            .any(|k| fields.contains(k));
        if field || wants_state {
            defs.extend(self.rows("field", name, scope, limit + 1)?);
        }
        let mut v = json!({"name":name,"evidence":"inferred","incomplete":false,"output_limited":false,"status":"resolved"});
        if defs.len() != 1 {
            v["status"] = json!(if defs.is_empty() {
                "unresolved"
            } else {
                "ambiguous"
            });
            v["incomplete"] = json!(true);
            let more = defs.len() > limit;
            section(
                &mut v,
                "candidates",
                defs.into_iter().map(|x| loc(&x)).collect(),
                more,
                limit,
            );
            return Ok(v);
        }
        if field && q.get("select").is_none() && q.get("intent").is_none() {
            fields = BTreeSet::from(["signature", "state"]);
        }
        let d = &defs[0];
        let path = strv(d, "path");
        v["location"] = loc(d);
        if fields.contains("signature") {
            v["signature"] = d["detail"].clone();
            if strv(d, "detail").chars().count() >= parser::DETAIL_LIMIT {
                v["output_limited"] = json!(true)
            }
        }
        if fields.contains("type") {
            v["type"] = self
                .rows("types", name, Some((path, "")), 2)?
                .into_iter()
                .find(|r| r["line"] == d["line"] && r["column"] == d["column"])
                .map_or(Value::Null, |r| r["detail"].clone());
        }
        if q["save_result"] == true {
            ensure!(!field, "field handles are unsupported");
            v["items"] = json!([d]);
        }
        let gaps = self.rows("coverage", "", Some((path, "")), 1)?;
        if !gaps.is_empty()
            || !self
                .rows("diagnostics", "", Some((path, "")), 1)?
                .is_empty()
        {
            v["incomplete"] = json!(true);
            v["partial_extraction"] = json!(true);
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
            let mut query = json!({"op":key,"name":name});
            if key != "references" {
                query["file"] = json!(path)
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
                    "writes" => matches!(strv(r, "access"), "write" | "read_write" | "unknown"),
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

fn position(s: &Value) -> String {
    format!(
        "{}:{}:{}",
        strv(s, "path").escape_debug(),
        s["line"],
        s["column"]
    )
}

pub fn render(v: &Value) -> String {
    let mut lines = vec![format!(
        "{} · {} · inferred",
        strv(v, "name").escape_debug(),
        strv(v, "status")
    )];
    if v["location"].is_object() {
        lines.push(position(&v["location"]))
    }
    for key in ["signature", "type", "handle", "warning"] {
        if let Some(x) = v.get(key) {
            lines.push(format!("{key} {x}"))
        }
    }
    if let Some(properties) = v["properties"].as_object() {
        for (k, p) in properties {
            let mut line = format!("{k} {}", strv(p, "evidence"));
            if let Some(risk) = p["risk"].as_str() {
                line.push_str(&format!(" · {risk}"))
            }
            if let Some(claim) = p.get("declared") {
                line.push_str(&format!(" {claim}"))
            }
            lines.push(line);
        }
    }
    for k in [
        "candidates",
        "callers",
        "callees",
        "dependencies",
        "impact",
        "references",
        "effects",
        "mutations",
        "throws",
        "unknowns",
        "paths",
        "state",
        "reads",
        "writes",
    ] {
        let section = &v[k];
        let Some(items) = section["items"].as_array() else {
            continue;
        };
        lines.push(format!(
            "{k} {}/{}{}",
            items.len(),
            section["observed"],
            if section["more"] == true { "+" } else { "" }
        ));
        if let Some(b) = section["basis"].as_str() {
            lines.push(b.into())
        }
        for item in items {
            if k == "paths" {
                let mut chain = vec![format!(
                    "  {} {}",
                    strv(item, "kind").escape_debug(),
                    strv(item, "evidence")
                )];
                if let Some(steps) = item["chain"].as_array() {
                    for step in steps {
                        let mut text =
                            format!("{} {}", position(step), strv(step, "via").escape_debug());
                        for key in ["scope", "condition", "timing"] {
                            if let Some(value) = step.get(key) {
                                text.push_str(&format!(" {key}={value}"))
                            }
                        }
                        chain.push(text);
                    }
                }
                if let Some(site) = item.get("site") {
                    chain.push(position(site))
                }
                if let Some(reason) = item.get("reason").filter(|_| item["evidence"] == "unknown") {
                    chain.push(reason.to_string())
                }
                lines.push(chain.join(" → "));
                continue;
            }
            let site = item.get("site").unwrap_or(item);
            let mut parts = vec![position(site)];
            if let Some(detail) = item.get("detail").filter(|_| item["match"].is_string()) {
                parts.push(detail.to_string());
            }
            for field in [
                "kind",
                "evidence",
                "match",
                "access",
                "name",
                "owner",
                "via",
                "scope",
                "target",
                "condition",
                "timing",
                "reason",
                "depth",
                "parent",
            ] {
                if let Some(val) = item.get(field).filter(|x| !x.is_null()) {
                    parts.push(match field {
                        "condition" | "depth" | "parent" => format!("{field}={val}"),
                        _ => val
                            .as_str()
                            .map(|s| s.escape_debug().to_string())
                            .unwrap_or_else(|| val.to_string()),
                    });
                }
            }
            for key in ["timing_at", "condition_at"] {
                if let Some(at) = item.get(key) {
                    parts.push(format!("{key}={}", position(at)))
                }
            }
            if item["direct"] == false {
                parts.push("transitive".into())
            }
            if let Some(target) = item.get("definition") {
                parts.push(format!("→ {}", position(target)))
            }
            lines.push(format!("  {}", parts.join(" ")));
        }
    }
    for key in [
        "incomplete",
        "truncated",
        "partial_extraction",
        "output_limited",
        "unknown_count",
        "possible_conflicts",
        "refresh",
        "skipped",
    ] {
        if let Some(x) = v
            .get(key)
            .filter(|x| **x != false && **x != 0 && x.as_array().is_none_or(|a| !a.is_empty()))
        {
            if let Some(a) = x.as_array().filter(|_| key == "skipped") {
                lines.push(format!("skipped {}", a.len()))
            } else {
                lines.push(format!("{key} {x}"))
            }
        }
    }
    lines.push("Syntax candidates. Absence of risk is not a guarantee.".into());
    lines.join("\n")
}
