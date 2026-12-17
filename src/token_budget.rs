//! A byte-level tokenizer starts with at most one token per UTF-8 byte.
//! Merges can only reduce the count. Measure the final encoded payload,
//! reserving one byte for println! (also on MCP for identical page cuts).
use serde_json::{json, Value};
use std::fmt::Write;

pub const MIN: usize = 128;
pub const MAX: usize = 1 << 20;
pub const HELP: &str = "Find, parser reads and dependency (without --changed):
  --max-tokens 128..1048576 (conservative UTF-8 byte bound)
  --expand N selects one ranked effect or one item from the bounded query page (find requires --format agent)";

pub fn schema() -> Value {
    json!({"type":"integer","minimum":MIN,"maximum":MAX,
        "description":"Find, parser reads and dependency without changed. Upper bound for byte-level BPE via UTF-8 bytes of decoded output. Use expand for one ranked result. Find expansion requires agent format."})
}

pub fn item_query(q: &Value) -> Option<&str> {
    let op = q["op"].as_str()?;
    matches!(
        op,
        "symbols"
            | "definitions"
            | "references"
            | "types"
            | "implementations"
            | "imports"
            | "callers"
            | "callees"
            | "impact"
            | "diagnostics"
            | "expand"
    )
    .then_some(op)
}

fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub fn items(
    v: Value,
    text: bool,
    max: Option<usize>,
    bytes: Option<usize>,
    expand: Option<usize>,
) -> String {
    ranked_items(v, text, max, bytes, expand, |page| {
        if text {
            item_text(page)
        } else {
            page.to_string()
        }
    })
}

pub fn ranked_items(
    mut v: Value,
    text: bool,
    tokens: Option<usize>,
    bytes: Option<usize>,
    expand: Option<usize>,
    serialize: impl Fn(&Value) -> String,
) -> String {
    let count = rows(&v["items"]).len();
    let checked = rows(&v["items"])
        .iter()
        .any(|r| r.get("verification").is_some());
    let items = v["items"].as_array_mut().unwrap();
    for (i, row) in items.iter_mut().enumerate() {
        if row.get("rank").is_none() {
            row["rank"] = json!(i + 1);
        }
    }
    if let Some(rank) = expand {
        let shared = astlynx::context::Shared::take(items);
        items.retain(|row| row["rank"] == rank);
        shared.restore(items);
    }
    v["summary"] = json!({"total":count, "skipped":rows(&v["skipped"]).len(),
        "partial":rows(&v["partial_extraction"]).len(), "budget_truncated":false});
    fit(
        v,
        tokens,
        bytes,
        text,
        &["items", "possible_misses", "partial_extraction", "skipped"],
        |page| {
            page["summary"]["omitted"] = json!(count - rows(&page["items"]).len());
            if checked
                && rows(&page["items"])
                    .iter()
                    .all(|r| r.get("verification").is_none())
            {
                page["summary"]["verification_omitted"] = json!(true);
            }
            if let Some(n) = page["cross_check"]["possible_misses"].as_u64() {
                page["cross_check"]["samples_omitted"] =
                    json!(n as usize - rows(&page["possible_misses"]).len());
            }
            serialize(page)
        },
        |page, _| {
            // Keep text warnings in text. If even an empty page is too large,
            // fit falls through to the fixed-size incomplete-evidence notice.
            if text {
                return serialize(page);
            }
            let mut summary = page["summary"].clone();
            if page.get("cross_check").is_some() {
                summary["cross_check_omitted"] = json!(true);
            }
            let mut minimal = json!({"evidence":page["evidence"],"items":[],"summary":summary,
               "truncated":page["truncated"],"coverage_truncated":page["coverage_truncated"]});
            if let Some(id) = page.get("handle") {
                minimal["handle"] = id.clone();
            }
            minimal.to_string()
        },
    )
}

pub(crate) fn write_cross_check(out: &mut String, v: &Value) {
    if let Some(c) = v.get("cross_check") {
        write!(
            out,
            "\nCross-check · exact spellings {} · {} ambiguous · {} unmatched · {} unchecked · other symbols {}\nIndexed definitions {} · files scanned {} · text hits {} · possible misses {} ({} omitted) · LSP {} · completeness unknown",
            c["exact"], c["ambiguous"], c["unmatched"], c["unchecked"], c["other_symbol"],
            c["indexed_definitions"], c["files_scanned"], c["text_hits"], c["possible_misses"],
            c["samples_omitted"], c["lsp"].as_str().unwrap()
        ).unwrap();
        for warning in rows(&c["warnings"]) {
            write!(out, "\nWarning: {}", warning.as_str().unwrap()).unwrap();
        }
        for r in rows(&v["possible_misses"]) {
            let path = crate::output::items::escaped(r["path"].as_str().unwrap());
            let hint = if r["call_hint"] == true {
                " (call hint)"
            } else {
                ""
            };
            write!(out, "\n? {path}:{}:{}{hint}", r["line"], r["column"]).unwrap();
        }
    }
}

fn item_text(v: &Value) -> String {
    let s = &v["summary"];
    let mut out = format!(
        "inferred · {} · {} omitted · traversal truncated={}",
        v["basis"].as_str().unwrap_or("syntax candidates"),
        s["omitted"],
        v["truncated"]
    );
    write_cross_check(&mut out, v);
    if let Some(id) = v["handle"].as_str() {
        write!(out, "\nResult: {id}").unwrap();
    }
    for r in rows(&v["items"]) {
        let field = |key: &str| crate::output::items::escaped(r[key].as_str().unwrap_or(""));
        let label = if r.get("depth").is_some() {
            crate::output::items::impact_label(r, r["rank"].as_u64().unwrap() as usize)
        } else {
            format!("#{} ", r["rank"])
        };
        write!(
            out,
            "\n{label}{}:{}:{} ",
            field("path"),
            r["line"],
            r["column"]
        )
        .unwrap();
        if let Some(label) = r["text_match"].as_str() {
            write!(out, "[{label}] ").unwrap();
        }
        if let Some(reason) = r["match"].as_str() {
            write!(out, "[{reason}] ").unwrap();
        }
        write!(
            out,
            "{} {} {}",
            field("name"),
            field("owner"),
            field("detail")
        )
        .unwrap();
        if r.get("context").is_some() {
            out.push('\n');
            crate::output::items::write_context(&mut out, r);
            out.pop();
        }
        if let Some(value) = r.get("verification") {
            write!(out, "\n  verification {value}").unwrap();
        }
    }
    for key in ["partial", "skipped", "verification_omitted"] {
        if let Some(n) = s.get(key).filter(|n| **n != 0) {
            write!(out, "\n{key} {n}").unwrap();
        }
    }
    for path in rows(&v["skipped"]) {
        write!(out, "\n  skipped {path}").unwrap();
    }
    if v["coverage_truncated"] == true {
        out.push_str("\nCoverage truncated");
    }
    out
}

// Drop optional excerpts before losing coordinates or chains. Leave warnings,
// evidence and unrelated fields (including declared contracts) alone.
fn remove_context(v: &mut Value) -> bool {
    let mut removed = false;
    for key in ["items", "effects"] {
        if let Some(rows) = v.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                if row["context"]["lines"].is_array() || row["context"]["shared"].is_number() {
                    row.as_object_mut().unwrap().remove("context");
                    removed = true;
                }
            }
        }
    }
    removed
}

pub fn fit(
    mut v: Value,
    tokens: Option<usize>,
    bytes: Option<usize>,
    text: bool,
    sections: &[&str],
    serialize: impl Fn(&mut Value) -> String,
    minimal: impl Fn(&Value, bool) -> String,
) -> String {
    let full = serialize(&mut v);
    let Some(max) = tokens
        .into_iter()
        .chain(bytes)
        .min()
        .filter(|&n| full.len() >= n)
    else {
        return full;
    };
    let reason = if tokens == Some(max) {
        "max_tokens"
    } else {
        "budget"
    };
    v["summary"]["budget_truncated"] = json!(true);
    // Byte-only ranked item views use the same excerpt policy as token limits.
    // Preserve the existing byte-only effects renderer and its own notices.
    let report_limit = tokens.is_some() || v["items"].is_array();
    let dropped = report_limit && remove_context(&mut v);
    if report_limit {
        v["summary"]["truncated_by"] = json!(reason);
        if dropped {
            v["summary"]["context_omitted"] = json!(true);
        }
    }
    let render = |mut out: String| {
        if text && report_limit {
            write!(out, "\nTruncated by {reason}").unwrap();
            if dropped {
                out.push_str(" · context omitted");
            }
        }
        out
    };
    let candidate = |page: &mut Value| render(serialize(page));
    if let Some(out) = prefix(&v, sections, max, candidate) {
        return out;
    }
    // If even one ranked effect cannot fit, try risk names in place of
    // detailed assessments. Keep the original value for the warning fallback.
    if tokens.is_some() && !text && v["properties"].is_object() {
        let mut compact = v.clone();
        compact["risks"] = json!(crate::output::risk_names(&v));
        compact.as_object_mut().unwrap().remove("properties");
        if let Some(out) = prefix(&compact, sections, max, candidate) {
            return out;
        }
    }
    truncate(&mut v, sections, 0);
    let empty = candidate(&mut v);
    if empty.len() < max {
        return empty;
    }
    let fallback = render(minimal(&v, text));
    if fallback.len() < max {
        return fallback;
    }
    tiny(&v, text, reason, max)
}

fn truncate(page: &mut Value, sections: &[&str], mut keep: usize) {
    for key in sections {
        if let Some(list) = page.get_mut(key).and_then(Value::as_array_mut) {
            list.truncate(keep);
            keep -= list.len();
        }
    }
}

// Measure each candidate with its counters and notices. Only whole rows
// participate, in section priority order.
fn prefix(
    v: &Value,
    sections: &[&str],
    max: usize,
    render: impl Fn(&mut Value) -> String,
) -> Option<String> {
    let mut high: usize = sections.iter().map(|k| rows(&v[k]).len()).sum();
    let mut low = 1;
    let mut best = None;
    while low <= high {
        let count = (low + high) / 2;
        let mut page = v.clone();
        truncate(&mut page, sections, count);
        let rendered = render(&mut page);
        if rendered.len() < max {
            best = Some(rendered);
            low = count + 1;
        } else {
            high = count - 1;
        }
    }
    best
}

// A warning-only result must never look like an empty successful analysis.
// Start with a fixed notice that fits MIN, then add the most important facts.
fn tiny(v: &Value, text: bool, reason: &str, max: usize) -> String {
    let s = &v["summary"];
    let mut notice = json!({"truncated_by":reason,"warning":"Incomplete syntax evidence"});
    let mut out = format!("Truncated by {reason} · Incomplete syntax evidence");
    let mut add = |key: &str, value: &Value| {
        if value.is_null()
            || value == 0
            || value == false
            || value.as_array().is_some_and(Vec::is_empty)
        {
            return;
        }
        if text {
            let extra = format!(" · {key} {value}");
            if out.len() + extra.len() < max {
                out.push_str(&extra);
            }
        } else {
            notice[key] = value.clone();
            if notice.to_string().len() >= max {
                notice.as_object_mut().unwrap().remove(key);
            }
        }
    };
    add("handle", &v["handle"]);
    add("unknown", &s["unknown"]);
    add("skipped", &s["skipped"]);
    if v.get("cross_check").is_some() {
        add("cross_check_omitted", &json!(true));
    }
    add("possible_conflicts", &v["possible_conflicts"]);
    if v["properties"].is_object() {
        add("risks", &json!(crate::output::risk_names(v)));
    }
    add("scan_incomplete", &v["scan_incomplete"]);
    add("incomplete", &v["incomplete"]);
    add("truncated", &v["truncated"]);
    add("coverage_truncated", &v["coverage_truncated"]);
    for key in [
        "partial",
        "partial_libraries",
        "verification_omitted",
        "context_omitted",
        "omitted",
    ] {
        add(key, &s[key]);
    }
    if text {
        out
    } else {
        notice.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_yield_to_rows_and_unavailable_warnings() {
        let v = json!({"evidence":"inferred","basis":"syntax candidates","truncated":false,
        "items":[
            {"path":"a.ts","line":5,"column":3,"context":{"start_line":4,"lines":["🌲".repeat(500)]}},
            {"path":"b.ts","line":4,"column":2,"context":{"unavailable":"file changed"}}
        ]});
        for text in [false, true] {
            let full = items(v.clone(), text, Some(4096), None, None);
            assert!(full.contains('🌲'));
            assert_eq!(
                items(v.clone(), text, Some(full.len() + 1), None, None),
                full
            );
            for max in [MIN, 256, 512, full.len()] {
                let out = items(v.clone(), text, Some(max), None, None);
                assert!(out.len() < max && out.contains("max_tokens"));
                assert!(!out.contains('🌲'));
                if !text {
                    serde_json::from_str::<Value>(&out).unwrap();
                }
                if max >= 512 {
                    assert!(out.contains("a.ts") && out.contains("file changed"));
                    assert!(out.contains(if text {
                        "context omitted"
                    } else {
                        "context_omitted"
                    }));
                }
            }
        }
    }

    #[test]
    fn hidden_verification_is_explicit() {
        let v = json!({"evidence":"inferred","items":[{"verification":{"unavailable":["missing"]}},{}]});
        let out = items(v, false, Some(512), None, Some(2));
        let page: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(page["summary"]["verification_omitted"], true);
        assert_eq!(page["summary"]["budget_truncated"], false);
    }
}
