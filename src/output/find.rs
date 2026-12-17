//! CLI and MCP share one serializer and the same whole-row budget cuts.
use super::{items::escaped, rows, token_budget};
use serde_json::{json, Value};
use std::fmt::Write;

pub(super) fn render(
    mut v: Value,
    text: bool,
    tokens: Option<usize>,
    budget: Option<usize>,
) -> String {
    let total = rows(&v["items"]).len();
    v["summary"] = json!({"total":total,"skipped":rows(&v["skipped"]).len(),
        "partial":rows(&v["partial_extraction"]).len(),"budget_truncated":false});
    token_budget::fit(
        v,
        tokens,
        budget,
        text,
        &["items", "partial_extraction", "skipped"],
        |page| {
            page["summary"]["omitted"] = json!(total - rows(&page["items"]).len());
            if tokens.is_none() && page["summary"]["budget_truncated"] == true {
                page["summary"]["truncated_by"] = json!("budget");
            }
            if text {
                display(page, tokens.is_some())
            } else {
                page.to_string()
            }
        },
        |page, text| {
            if text {
                "Incomplete syntax evidence".into()
            } else {
                json!({"evidence":"inferred","ambiguity":page["ambiguity"],"summary":page["summary"],"truncated":page["truncated"]}).to_string()
            }
        },
    )
}

fn display(v: &Value, tokens: bool) -> String {
    let field = |key: &str| v[key].as_str().unwrap_or_default();
    let mut out = format!(
        "{} {} · {} · inferred",
        field("task"),
        field("name"),
        field("ambiguity")
    );
    for warning in rows(&v["warnings"]) {
        write!(out, "\n! {}", warning.as_str().unwrap()).unwrap();
    }
    for row in rows(&v["items"]) {
        let field = |key: &str| escaped(row[key].as_str().unwrap_or_default());
        write!(
            out,
            "\n[{}:{}] {}:{}:{}",
            field("kind"),
            field("match"),
            field("path"),
            row["line"],
            row["column"]
        )
        .unwrap();
        if let Some(line) = row["context"]["lines"][0].as_str() {
            write!(out, "  {}", escaped(line)).unwrap();
        } else if let Some(reason) = row["context"]["unavailable"].as_str() {
            write!(out, "  ({reason})").unwrap();
        }
        if let Some(target) = row.get("target") {
            write!(
                out,
                " → {}:{}",
                escaped(target["path"].as_str().unwrap()),
                target["line"]
            )
            .unwrap();
        }
    }
    let summary = &v["summary"];
    if v["incomplete"] == true {
        write!(
            out,
            "\n! Incomplete coverage · {} gaps · {} skipped",
            summary["partial"], summary["skipped"]
        )
        .unwrap();
    }
    if v["coverage_truncated"] == true {
        out.push_str(" · coverage_truncated");
    }
    if v["truncated"] == true {
        out.push_str("\n... truncated");
    }
    if summary["budget_truncated"] == true {
        write!(out, "\n{} omitted", summary["omitted"]).unwrap();
        if !tokens {
            out.push_str(" · truncated by budget");
        }
    }
    out
}
