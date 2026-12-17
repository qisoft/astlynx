//! A display-only view. Rank before grouping so a budget cut or --expand
//! always addresses the same candidates as the daemon's original page.
use super::{field, rows, token_budget, Options};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt::Write};

pub(super) fn scoped_file(q: &Value) -> Option<String> {
    let file = q["file"].as_str()?;
    let root = std::path::Path::new(q["root"].as_str()?)
        .canonicalize()
        .ok()?;
    let path = root.join(file).canonicalize().ok()?;
    Some(path.strip_prefix(root).ok()?.to_str()?.to_owned())
}

// Check the original page before the budget fitter drops auxiliary sections.
pub(super) fn warn_scope(v: &mut Value, file: &str) {
    let warning = if rows(&v["skipped"]).iter().any(|path| path == file) {
        "Selected file was skipped."
    } else if rows(&v["partial_extraction"])
        .iter()
        .any(|gap| gap["path"] == file)
    {
        "Selected file has partial extraction."
    } else {
        return;
    };
    if let Some(warnings) = v["warnings"].as_array_mut() {
        warnings.push(json!(warning));
    } else {
        v["warnings"] = json!([warning]);
    }
}

pub(super) fn render(mut v: Value, options: &Options) -> String {
    if v.get("item_kind").is_some() {
        // Route can return three independently limited pages. Keep the primary
        // answer first and give the supplemental rows distinct ranks.
        let kind = v["item_kind"].take();
        let definitions = v["definitions"].take();
        let calls = v["calls"]["items"].take();
        let items = v["items"].as_array_mut().unwrap();
        for row in &mut *items {
            row["kind"] = kind.clone();
        }
        for (kind, section) in [("definition", definitions), ("caller", calls)] {
            if let Value::Array(section) = section {
                for mut row in section {
                    row["kind"] = json!(kind);
                    items.push(row);
                }
            }
        }
    }
    token_budget::ranked_items(
        v,
        true,
        options.max_tokens,
        options.budget,
        options.expand,
        |page| serialize(page, options.expand.is_some()),
    )
}

fn serialize(v: &Value, expanded: bool) -> String {
    let summary = &v["summary"];
    let items = rows(&v["items"]);
    let mut out = format!("{} · {}", field(v, "evidence"), field(v, "basis"));
    if v.get("strategy").is_some() {
        write!(
            out,
            "\n{} {} · {} · {} · {}",
            field(v, "task"),
            field(v, "name").escape_debug(),
            field(v, "strategy"),
            field(v, "reason"),
            field(v, "ambiguity")
        )
        .unwrap();
        if let Some(basis) = v["calls"]["basis"].as_str() {
            write!(out, "\ncallers · {basis}").unwrap();
        }
    }
    if let Some(refresh) = v.get("refresh") {
        write!(out, "\n{refresh} generation {}", v["generation"]).unwrap();
    }
    let common = items
        .first()
        .and_then(|r| r["name"].as_str())
        .filter(|name| !name.is_empty() && items.iter().all(|r| r["name"] == *name));
    if let Some(name) = common.filter(|name| v["name"] != *name) {
        write!(out, " · {}", name.escape_debug()).unwrap();
    }
    write!(out, " · {}/{}", items.len(), summary["total"]).unwrap();
    if summary["omitted"] != 0 {
        write!(out, " ({} omitted)", summary["omitted"]).unwrap();
    }

    token_budget::write_cross_check(&mut out, v);
    if let Some(id) = v["handle"].as_str() {
        write!(out, "\nResult: {id}").unwrap();
    }
    write_groups(&mut out, items, common.is_none(), expanded);
    write_warnings(&mut out, v);
    out
}

fn write_groups(out: &mut String, items: &[Value], show_names: bool, expanded: bool) {
    let mut paths = BTreeMap::<_, Vec<_>>::new();
    for row in items {
        paths.entry(field(row, "path")).or_default().push(row);
    }
    let mut details = BTreeMap::new();
    for (path, group) in paths {
        write!(out, "\n{path:?}").unwrap();
        for row in group {
            let label = super::items::impact_label(row, row["rank"].as_u64().unwrap() as usize);
            if label.is_empty() {
                write!(out, "\n #{} ", row["rank"]).unwrap();
            } else {
                write!(out, "\n {label}").unwrap();
            }
            write!(out, "{}:{}", row["line"], row["column"]).unwrap();
            if let Some(kind) = row["kind"].as_str() {
                write!(out, " {kind}").unwrap();
            }
            if let Some(label) = row["text_match"].as_str() {
                write!(out, " [{label}]").unwrap();
            }
            if let Some(reason) = row["match"].as_str() {
                write!(out, " [{reason}]").unwrap();
            }
            if row["declaration_hint"] == true {
                out.push_str(" declaration?");
            }
            if show_names {
                write!(out, " {}", field(row, "name").escape_debug()).unwrap();
            }
            if let Some(owner) = row["owner"]
                .as_str()
                .filter(|s| !s.is_empty() && *s != "<module>")
            {
                write!(out, " {}", owner.escape_debug()).unwrap();
            }
            if let Some(detail) = row["detail"].as_str().filter(|s| {
                !s.is_empty() && (expanded || (*s != "identifier" && row["name"] != *s))
            }) {
                if let Some(rank) = details.get(detail) {
                    write!(out, " =#{rank}").unwrap();
                } else {
                    write!(out, " {detail:?}").unwrap();
                    details.insert(detail, &row["rank"]);
                }
            }
            if expanded {
                if let Some(target) = row.get("target") {
                    write_metadata(out, "target", target);
                }
            }
            if let Some(check) = row.get("verification") {
                write_metadata(out, "LSP", check);
            }
            if let Some(context) = row.get("context") {
                if let Some(import) = context.get("import") {
                    write_window(out, import);
                }
                write_window(out, context);
            }
        }
    }
}

fn write_window(out: &mut String, context: &Value) {
    if let Some(line) = context["shared"].as_u64() {
        write!(out, "\n  see window at line {line}").unwrap();
        return;
    }
    if let Some(reason) = context["unavailable"].as_str() {
        write!(out, "\n  context unavailable ({reason})").unwrap();
    }
    if context["clipped"] == true {
        out.push_str(" [clipped]");
    }
    let start = context["start_line"].as_u64().unwrap_or(1);
    for (offset, line) in rows(&context["lines"]).iter().enumerate() {
        write!(out, "\n  {} | \"", start + offset as u64).unwrap();
        for ch in line.as_str().unwrap_or("").chars() {
            if ch == '\t' {
                out.push(ch);
            } else {
                out.extend(ch.escape_debug());
            }
        }
        out.push('"');
    }
}

// JSON escapes ASCII controls. Also neutralize Unicode controls, line separators
// and bidi overrides inside source paths, target details and provider replies.
fn write_metadata(out: &mut String, label: &str, value: &Value) {
    write!(out, "\n  {label} ").unwrap();
    for ch in value.to_string().chars() {
        if ch.is_ascii_graphic() || ch == ' ' {
            out.push(ch);
        } else {
            out.extend(ch.escape_debug());
        }
    }
}

fn write_warnings(out: &mut String, v: &Value) {
    let summary = &v["summary"];
    for warning in rows(&v["warnings"]).iter().filter_map(Value::as_str) {
        write!(out, "\n! {}", warning.escape_debug()).unwrap();
    }
    for key in [
        "truncated",
        "incomplete",
        "scan_incomplete",
        "coverage_truncated",
    ] {
        if v[key] == true {
            write!(out, "\n{key}").unwrap();
        }
    }
    // Use counts from the original page. Listing project-wide gaps here can
    // push source excerpts out of the budget before a single row is cut.
    for key in ["partial", "skipped", "verification_omitted"] {
        if let Some(value) = summary.get(key).filter(|n| **n != 0) {
            write!(out, "\n{key} {value}").unwrap();
        }
    }
    if summary["partial"] != 0 || summary["skipped"] != 0 {
        out.push_str("\nCoverage details in JSON");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_preserves_tabs_and_yields_to_coordinates() {
        let mut query = json!({"op":"references","format":"agent","budget":1024});
        let mut v = json!({"basis":"syntax","evidence":"inferred","items":[
            {"path":"a.ts","line":2,"column":3,"context":{"lines":["\tcall();\x1b"]}}
        ]});
        let full = render(v.clone(), &Options::parse(&query).unwrap());
        assert!(
            full.contains("\tcall();") && !full.contains('\x1b'),
            "{full}"
        );
        v["items"][0]["context"]["lines"] = json!(["x".repeat(1200)]);
        v["skipped"] = json!(["bad.ts", "y".repeat(1200)]);
        for expand in [false, true] {
            if expand {
                query["expand"] = json!(1);
            }
            let out = render(v.clone(), &Options::parse(&query).unwrap());
            assert!(
                out.len() < 1024 && out.contains("#1 2:3") && out.contains("context omitted"),
                "{out}"
            );
            assert!(
                out.contains("skipped 2") && !out.contains("bad.ts"),
                "{out}"
            );
        }
    }

    #[test]
    fn warning_only_route_retains_scan_uncertainty() {
        let v = json!({"strategy":"lexical","basis":"x".repeat(200),"items":[],
            "scan_incomplete":true,"incomplete":true,"truncated":true});
        let q = json!({"op":"route","format":"agent","max_tokens":128});
        let out = render(v, &Options::parse(&q).unwrap());
        assert!(
            out.len() < 128
                && out.contains("scan_incomplete true")
                && out.contains("· incomplete true"),
            "{out}"
        );
    }

    #[test]
    fn supplemental_route_ranks_and_untrusted_metadata() {
        let marker = "\u{202e}\u{2028}\u{9b}\x1b\n";
        let result = json!({
            "strategy":"graph","name":"call","task":"references","item_kind":"reference",
            "items":vec![json!({"name":"call"});500],
            "calls":{"items":[{"name":"call","path":"x","line":2,"column":3,
                "verification":{"unavailable":[marker]},"target":{"path":marker}}]},
            "partial_extraction":[{"path":marker,"line":1,"column":1,"detail":marker}],
            "coverage_truncated":true,"truncated":true
        });
        let options = Options::parse(&json!({"op":"route","format":"agent","expand":501})).unwrap();
        let out = render(result, &options);
        assert!(out.contains("#501 2:3 caller") && out.contains("500 omitted"));
        assert!(
            out.contains("LSP") && out.contains("target") && out.contains("coverage_truncated")
        );
        assert!(!out.contains(['\u{202e}', '\u{2028}', '\u{9b}', '\x1b']));
        assert!(out.contains("partial 1"));
        assert_eq!(out.matches(r"\u{202e}").count(), 2);
    }
}
