//! Client-side views over a complete daemon response. Filters never alter the
//! traversal, property assessments, or memoized evidence.
mod find;
use crate::token_budget;
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write;
mod agent;
pub(crate) mod items;
pub(crate) mod rename;

pub const HELP: &str =
    "Item searches, find and route: --format agent [--expand N] [--budget N] [--max-tokens N]
Rename and apply: --format agent (all edits, no budgets or expansion)
Effects, property and dependency views (also with --json):
  --summary  --limit 1..500  --budget 1024..1048576 (UTF-8 bytes)
  --depth 0..32 (direct = 0)  --only KIND[,KIND...]  --exclude-tests
  --confidence proven|declared|inferred|unknown  --expand N (1-based effect)";

const CONFIDENCE: [&str; 4] = ["proven", "declared", "inferred", "unknown"];
const MIN_BYTES: usize = 1024;
const MAX_BYTES: usize = 1 << 20;

pub fn extend_schema(properties: &mut Value) {
    properties["max_tokens"] = token_budget::schema();
    properties.as_object_mut().unwrap().extend(json!({
        "summary":{"type":"boolean","description":"Compact effects, property or dependency report. Defaults to four examples."},
        "budget":{"type":"integer","minimum":MIN_BYTES,"maximum":MAX_BYTES,"description":"UTF-8 bytes of result text, excluding JSON-RPC framing"},
        "depth":{"type":"integer","minimum":0,"maximum":32,"description":"Maximum impact depth 1..32 (direct callers = 1), or displayed effect depth 0..32 (direct effects = 0)"},
        "scope":{"type":"string","minLength":1,"description":"Project-relative directory for impact caller sites at every depth. Symbol queries only."},
        "only":{"type":"string","description":"Comma-separated exact effect kinds"},
        "exclude_tests":{"type":"boolean","description":"Hide effects with test paths in their chain or site"},
        "confidence":{"type":"string","enum":CONFIDENCE,"description":"Exact effect evidence label"},
        "expand":{"type":"integer","minimum":1,"maximum":1500,"description":"One ranked effect or item (agent or max_tokens). 1..500, up to 1500 for agent route and find."},
        "limit":{"type":"integer","description":"Rows per section. For effects, properties and dependencies, 1..500 selects compact output."}
    }).as_object().unwrap().clone());
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(default)]
struct Options {
    summary: bool,
    budget: Option<usize>,
    max_tokens: Option<usize>,
    limit: Option<usize>,
    depth: Option<usize>,
    expand: Option<usize>,
    only: Option<String>,
    confidence: Option<String>,
    exclude_tests: bool,
}

pub struct View {
    op: String,
    text: bool,
    agent: bool,
    agent_file: Option<String>,
    options: Options,
}

fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn test_path(site: &Value) -> bool {
    let raw = site["path"].as_str().unwrap_or("");
    let path = raw.to_ascii_lowercase();
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or("");
    parts.any(|p| matches!(p, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || file.starts_with("test_")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file.ends_with("_test.py")
        || file.ends_with("_test.rs")
        || raw.ends_with("Tests.cs")
        || raw.ends_with("Test.cs")
}

fn depth(effect: &Value) -> usize {
    let steps = rows(&effect["chain"]).len();
    if effect.get("site").is_some() {
        steps
    } else {
        steps.saturating_sub(1)
    }
}

fn priority(op: &str, e: &Value) -> u8 {
    let kind = e["kind"].as_str().unwrap_or("");
    match (op, kind) {
        ("transactions", "transaction")
        | ("invariants", "invariant.check")
        | ("idempotence", "event" | "mutation.increment" | "mutation.compound")
        | ("determinism", "random" | "time" | "network" | "fs.read" | "db.read") => 0,
        (
            _,
            "db.write" | "fs.write" | "network" | "event" | "transaction" | "mutation.increment"
            | "mutation.compound",
        ) => 1,
        _ if e["evidence"] == "unknown" || kind == "cycle" => 4,
        (_, "mutation.assign" | "mutation.delete" | "error") => 3,
        _ => 2,
    }
}

impl Options {
    fn parse(q: &Value) -> Result<Self> {
        for (key, min, max) in [
            ("budget", MIN_BYTES, MAX_BYTES),
            ("max_tokens", token_budget::MIN, token_budget::MAX),
            ("limit", 1, 500),
            ("depth", 0, 32),
            (
                "expand",
                1,
                if matches!(q["op"].as_str(), Some("route" | "find")) && q["format"] == "agent" {
                    1500
                } else {
                    500
                },
            ),
        ] {
            if let Some(value) = q.get(key) {
                ensure!(
                    value
                        .as_u64()
                        .is_some_and(|x| (min..=max).contains(&(x as usize))),
                    "{key} must be {min}..{max}"
                );
            }
        }
        Ok(serde_json::from_value(q.clone())?)
    }
}

impl View {
    pub fn parse(q: &mut Value, text: bool) -> Result<Option<Self>> {
        let op = q["op"].as_str().unwrap_or("");
        let agent = q["format"] == "agent";
        if op == "inspect" {
            return Ok(None);
        }
        let rename = agent && matches!(op, "rename" | "apply");
        if rename {
            ensure!(
                ["budget", "max_tokens", "limit", "expand"]
                    .iter()
                    .all(|k| q.get(k).is_none()),
                "format agent for rename and apply does not support budgets, limits or expansion"
            );
        }
        ensure!(
            !agent
                || rename
                || matches!(op, "route" | "find")
                || token_budget::item_query(q).is_some(),
            "format agent requires an item search, find, route, rename or apply"
        );
        let tokens = q.get("max_tokens").is_some();
        let context = astlynx::context::parse(q)?.is_some();
        let save = q["save_result"] == true;
        let check = q["cross_check"] == true;
        let impact = op == "impact" && q["changed"] != true;
        let impact_text = impact && q["format"] == "text";
        let text =
            text || impact_text || ((context || tokens || check || save) && q["format"] == "text");
        let page = agent
            || save
            || check
            || impact_text
            || (context && op != "effects")
            || (tokens && token_budget::item_query(q).is_some());
        let filters = (!impact && q.get("depth").is_some())
            || ["summary", "only", "exclude_tests", "confidence"]
                .iter()
                .any(|key| q.get(key).is_some());
        if page || op == "find" {
            ensure!(
                q["changed"] != true && !filters,
                "item views do not support --changed or effect filters"
            );
            ensure!(
                agent || (tokens && op != "find") || q.get("expand").is_none(),
                "item expansion requires max_tokens or format agent"
            );
        } else if q["changed"] == true
            || !matches!(
                op,
                "effects"
                    | "dependency"
                    | "purity"
                    | "determinism"
                    | "idempotence"
                    | "transactions"
                    | "invariants"
            )
        {
            ensure!(!tokens, "max_tokens is unsupported for this operation");
            ensure!(
                !filters && q.get("budget").is_none() && q.get("expand").is_none(),
                "output filters require an effect, property or dependency query without --changed"
            );
            return Ok(None);
        }
        let options = Options::parse(q)?;
        let text = text || (op == "find" && q["format"] == "text");
        if op != "find" && !page && !text && options == Options::default() {
            return Ok(None);
        }
        if let Some(label) = &options.confidence {
            ensure!(
                CONFIDENCE.contains(&label.as_str()),
                "invalid confidence label"
            );
        }
        if let Some(kinds) = &options.only {
            ensure!(
                kinds.split(',').all(|k| !k.trim().is_empty()),
                "expected comma-separated effect kinds"
            );
        }
        let view = Self {
            op: op.into(),
            text,
            agent,
            agent_file: if agent { agent::scoped_file(q) } else { None },
            options,
        };
        // Keep display options local. In particular route validates its wire fields strictly.
        if agent && !rename {
            for key in ["format", "expand", "budget", "max_tokens"] {
                q.as_object_mut().unwrap().remove(key);
            }
        }
        Ok(Some(view))
    }

    fn matches(&self, e: &Value) -> bool {
        let o = &self.options;
        o.depth.is_none_or(|d| depth(e) <= d)
            && o.confidence.as_ref().is_none_or(|c| e["evidence"] == *c)
            && o.only
                .as_ref()
                .is_none_or(|s| s.split(',').any(|k| e["kind"] == k.trim()))
            && !(o.exclude_tests
                && (test_path(&e["site"]) || rows(&e["chain"]).iter().any(test_path)))
    }

    pub fn render(&self, mut v: Value) -> String {
        let o = &self.options;
        if self.agent && matches!(self.op.as_str(), "rename" | "apply") {
            return rename::render(&v);
        }
        if self.agent {
            if let Some(file) = &self.agent_file {
                agent::warn_scope(&mut v, file);
            }
            return agent::render(v, o);
        }
        if v.get("items").is_some() {
            if self.op == "find" {
                return find::render(v, self.text, o.max_tokens, o.budget);
            }
            return if o.max_tokens.is_some() || v.get("cross_check").is_some() {
                token_budget::items(v, self.text, o.max_tokens, o.budget, o.expand)
            } else {
                items::render(v, self.text, o.budget)
            };
        }
        let limit = o.limit.unwrap_or(if o.summary { 4 } else { 8 });
        let effects = v["effects"].as_array_mut().unwrap();
        let total = effects.len();
        let unknown = effects
            .iter()
            .filter(|e| e["evidence"] == "unknown")
            .count();
        let shared = astlynx::context::Shared::take(effects);
        effects.retain(|e| self.matches(e));
        let filtered = total - effects.len();
        effects.sort_by_key(|e| (priority(&self.op, e), depth(e)));
        let start = o.expand.unwrap_or(1) - 1;
        effects.drain(..start.min(effects.len()));
        effects.truncate(if o.expand.is_some() { 1 } else { limit });
        shared.restore(effects);
        for (i, e) in effects.iter_mut().enumerate() {
            e["rank"] = json!(start + i + 1);
            e["depth"] = json!(depth(e));
            if o.expand.is_none() && (!self.text || *o != Options::default()) {
                let chain = e.as_object_mut().unwrap().remove("chain").unwrap();
                if let Some(last) = rows(&chain).last().filter(|_| e.get("site").is_none()) {
                    e["site"] = last.clone();
                }
            }
        }

        let libraries = rows(&v["libraries"]);
        let partial = libraries
            .iter()
            .filter(|n| n["partial_extraction"] == true)
            .count();
        let library_count = libraries.len();
        if let Some(nodes) = v.get_mut("libraries").and_then(Value::as_array_mut) {
            nodes.truncate(limit);
            for node in nodes {
                node.as_object_mut().unwrap().remove("snippet");
                if let Some(original) = node.get_mut("original").and_then(Value::as_object_mut) {
                    original.remove("snippet");
                }
            }
        }
        let skipped = rows(&v["skipped"]).len();
        if let Some(paths) = v.get_mut("skipped").and_then(Value::as_array_mut) {
            paths.truncate(limit);
        }
        let calls = v.as_object_mut().unwrap().remove("library_calls");
        v["summary"] = json!({"total":total,"unknown":unknown,"filtered":filtered,
            "libraries":library_count,"library_calls_omitted":calls.as_ref().map_or(0, |c| rows(c).len()),
            "partial_libraries":partial,"skipped":skipped,"budget_truncated":false});
        for p in v["properties"].as_object_mut().unwrap().values_mut() {
            p.as_object_mut()
                .unwrap()
                .retain(|_, value| !value.is_null());
        }
        token_budget::fit(
            v,
            o.max_tokens,
            o.budget,
            self.text,
            &["effects", "libraries", "skipped"],
            |page| self.serialize(page),
            minimal,
        )
    }

    fn serialize(&self, v: &mut Value) -> String {
        v["summary"]["omitted"] =
            json!(v["summary"]["total"].as_u64().unwrap() as usize - rows(&v["effects"]).len());
        v["summary"]["libraries_omitted"] = json!(
            v["summary"]["libraries"].as_u64().unwrap() as usize - rows(&v["libraries"]).len()
        );
        v["summary"]["unknown_omitted"] = json!(
            v["summary"]["unknown"].as_u64().unwrap() as usize
                - rows(&v["effects"])
                    .iter()
                    .filter(|e| e["evidence"] == "unknown")
                    .count()
        );
        if self.text {
            self.format_text(v)
        } else {
            v.to_string()
        }
    }

    fn format_text(&self, v: &Value) -> String {
        let s = &v["summary"];
        let mut out = format!("{} effects · {} unknown · {} omitted ({} filtered) · traversal truncated={} · budget truncated={}\n",
            s["total"],s["unknown"],s["omitted"],s["filtered"],v["truncated"],s["budget_truncated"]);
        if v["libraries"].is_array() {
            writeln!(
                out,
                "{} libraries · {} omitted · {} partial · {} calls omitted",
                s["libraries"],
                s["libraries_omitted"],
                s["partial_libraries"],
                s["library_calls_omitted"]
            )
            .unwrap();
        }
        for n in rows(&v["libraries"]) {
            write!(
                out,
                "{}@{} {} {}:{}",
                field(n, "package"),
                field(n, "version"),
                field(n, "name"),
                items::escaped(field(n, "path")),
                n["line"]
            )
            .unwrap();
            let original = &n["original"];
            if let Some(src) = original["source"].as_str() {
                write!(
                    out,
                    " → {}:{}",
                    items::escaped(original["path"].as_str().unwrap_or(src)),
                    original["line"]
                )
                .unwrap();
            }
            out.push('\n');
        }
        for e in rows(&v["effects"]) {
            let mut line = String::new();
            write!(
                line,
                "#{} {} {} {}",
                e["rank"],
                if e["direct"] == true {
                    "direct"
                } else {
                    "via calls"
                },
                field(e, "evidence"),
                field(e, "kind")
            )
            .unwrap();
            if let (Some(id), Some(version)) =
                (e["model"]["id"].as_str(), e["model"]["version"].as_str())
            {
                write!(line, " [{id}@{version}]").unwrap();
            }
            for key in ["module", "target"] {
                if let Some(value) = e[key].as_str() {
                    write!(line, " {value}").unwrap();
                }
            }
            for step in rows(&e["chain"]).iter().chain(e.get("site")) {
                write!(
                    line,
                    " → {}:{}",
                    items::escaped(field(step, "path")),
                    step["line"]
                )
                .unwrap();
                if let Some(via) = step["via"].as_str() {
                    write!(line, " {} / {}", field(step, "from"), via).unwrap();
                }
            }
            if !self.options.summary || self.options.expand.is_some() || e["evidence"] == "unknown"
            {
                write!(line, " ({})", field(e, "reason")).unwrap();
            }
            writeln!(out, "{}", line.replace(['\r', '\n'], " ")).unwrap();
            items::write_context(&mut out, e);
        }
        for (key, p) in v["properties"].as_object().unwrap() {
            if !matches!(self.op.as_str(), "effects" | "dependency") && self.op != *key {
                continue;
            }
            write!(out, "{key} {}", field(p, "evidence")).unwrap();
            if !p["declared"].is_null() {
                write!(out, " {}", p["declared"]).unwrap();
            }
            if let Some(reason) = p["risk"].as_str() {
                write!(out, " · {reason}").unwrap();
            }
            if p["possible_conflict"] == true {
                out.push_str(" · possible conflict");
            }
            out.push('\n');
        }
        if s["skipped"] != 0 {
            writeln!(out, "{} skipped files · {}", s["skipped"], v["skipped"]).unwrap();
        }
        out.push_str(field(v, "scope"));
        out
    }
}

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("?")
}

// Even a single name or declared contract can exceed the budget. Only
// fixed property keys, counters and the analysis warning survive here.
pub fn risk_names(v: &Value) -> Vec<&str> {
    v["properties"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, p)| !p["risk"].is_null())
        .map(|(key, _)| key.as_str())
        .collect()
}

fn minimal(v: &Value, text: bool) -> String {
    let risks = risk_names(v);
    let s = &v["summary"];
    if text {
        format!("{} effects · {} unknown · {} omitted · traversal truncated={} · budget truncated=true · {} skipped files · {} partial libraries\nRisks {risks:?} · possible conflicts {}\n{}",s["total"],s["unknown"],s["omitted"],v["truncated"],s["skipped"],s["partial_libraries"],v["possible_conflicts"],field(v,"scope"))
    } else {
        json!({"summary":s,"effects":[],"truncated":v["truncated"],"risks":risks,"possible_conflicts":v["possible_conflicts"],"scope":v["scope"]}).to_string()
    }
}
