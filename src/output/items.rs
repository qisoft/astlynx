//! Text and budget handling for source-backed result pages.
use super::{field, rows};
use serde_json::{json, Value};
use std::fmt::Write;

pub(crate) fn escaped(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_control() && ch != '\t' {
            write!(out, "{}", ch.escape_default()).unwrap();
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn write_context(out: &mut String, row: &Value) {
    let Some(context) = row.get("context") else {
        return;
    };
    if let Some(import) = context.get("import") {
        write_window(out, import);
    }
    write_window(out, context);
}

fn write_window(out: &mut String, context: &Value) {
    if let Some(start) = context["shared"].as_u64() {
        writeln!(out, "  see window at line {start}").unwrap();
        return;
    }
    if let Some(reason) = context["unavailable"].as_str() {
        writeln!(out, "  context unavailable ({reason})").unwrap();
        return;
    }
    let start = context["start_line"].as_u64().unwrap_or(1);
    for (offset, line) in rows(&context["lines"]).iter().enumerate() {
        let line = line.as_str().unwrap_or_default();
        write!(out, "  {} | ", start + offset as u64).unwrap();
        out.push_str(&escaped(line));
        out.push('\n');
    }
}

pub(crate) fn impact_label(row: &Value, rank: usize) -> String {
    let Some(depth) = row.get("depth") else {
        return String::new();
    };
    let parent = row["parent"]
        .as_u64()
        .map_or_else(|| "root".to_owned(), |id| format!("#{id}"));
    format!("#{rank} depth={depth} parent={parent} ")
}

fn serialize(v: &Value, text: bool) -> String {
    if !text {
        return v.to_string();
    }
    let mut out = format!("{} · {}\n", field(v, "evidence"), field(v, "basis"));
    if let Some(id) = v["handle"].as_str() {
        writeln!(out, "Result: {id}").unwrap();
    }
    for (i, row) in rows(&v["items"]).iter().enumerate() {
        if row.get("depth").is_some() {
            out.push_str(&impact_label(row, i + 1));
        } else if let Some(rank) = row["rank"].as_u64() {
            write!(out, "#{} ", rank).unwrap();
        } else if v.get("handle").is_some() {
            write!(out, "#{} ", i + 1).unwrap();
        }
        if let Some(reason) = row["match"].as_str() {
            write!(out, "[{reason}] ").unwrap();
        }
        writeln!(
            out,
            "{}:{}:{} {} {}",
            escaped(field(row, "path")),
            row["line"],
            row["column"],
            escaped(field(row, "name")),
            escaped(field(row, "owner"))
        )
        .unwrap();
        write_context(&mut out, row);
        if let Some(check) = row.get("verification") {
            writeln!(out, "  LSP {check}").unwrap();
        }
    }
    if v["truncated"] == true {
        out.push_str("... truncated\n");
    }
    if let Some(paths) = v.get("skipped") {
        writeln!(out, "skipped {paths}").unwrap();
    }
    if v["budget_truncated"] == true {
        writeln!(
            out,
            "budget truncated · {} items omitted · {} skipped paths omitted",
            v["omitted"], v["skipped_omitted"]
        )
        .unwrap();
    }
    out.pop();
    out
}

pub(super) fn render(mut v: Value, text: bool, budget: Option<usize>) -> String {
    let full = serialize(&v, text);
    let Some(max) = budget.filter(|&max| full.len() >= max) else {
        return full;
    };
    v["budget_truncated"] = json!(true);
    v["skipped_omitted"] = json!(rows(&v["skipped"]).len());
    v.as_object_mut().unwrap().remove("skipped");
    let items = v["items"].take();
    let items = rows(&items);
    let (mut low, mut high) = (0, items.len());
    // The empty page contains only fixed evidence, counters and optional
    // watch metadata. Reserve one byte for the CLI newline.
    loop {
        let n = (low + high).div_ceil(2);
        v["items"] = json!(&items[..n]);
        v["omitted"] = json!(items.len() - n);
        let page = serialize(&v, text);
        if low == high {
            return page;
        }
        if page.len() < max {
            low = n;
        } else {
            high = n - 1;
        }
    }
}
