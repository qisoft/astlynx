//! Compact, advisory descriptions of the exact approved replacement spans.
use super::*;

fn kind(tree: Option<&tree_sitter::Tree>, start: usize, end: usize) -> &'static str {
    let mut node = tree.and_then(|t| t.root_node().descendant_for_byte_range(start, end));
    while let Some(n) = node {
        match n.kind() {
            "import_statement"
            | "import_from_statement"
            | "import_declaration"
            | "use_declaration"
            | "using_directive" => return "imports",
            "call" | "call_expression" | "invocation_expression" => {
                if n.child_by_field_name("function")
                    .is_some_and(|callee| callee.end_byte() == end)
                {
                    return "calls";
                }
                break;
            }
            _ => {}
        }
        node = n.parent();
    }
    "other"
}

// Start positions in the original document, even after apply has replaced it.
pub(super) fn coordinates(doc: &Document) -> impl Iterator<Item = (usize, usize)> + '_ {
    let (mut prev, mut line, mut column) = (0, 1, 1);
    doc.ranges.iter().map(move |&(start, _)| {
        for c in doc.before[prev..start].chars() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += c.len_utf16();
            }
        }
        prev = start;
        (line, column)
    })
}

pub(super) fn describe(
    root: &Path,
    modules: &[languages::Language],
    rename: &Rename,
    answer: &Value,
) -> Value {
    let mut counts = json!({"declarations":0, "imports":0, "calls":0, "other":0});
    let mut locations = BTreeMap::new();
    let mut unavailable = Vec::new();
    let def = &answer["definition"];
    for (path, doc) in &rename.documents {
        let file = path.strip_prefix(root).unwrap().to_str().unwrap();
        let tree = languages::for_path(modules, file).and_then(|l| l.tree(&doc.before).ok());
        if tree.is_none() {
            unavailable.push(file);
        }
        let mut positions = Vec::new();
        for (&(start, end), (line, column)) in doc.ranges.iter().zip(coordinates(doc)) {
            let category = if def["path"] == file && def["line"] == line && def["column"] == column
            {
                "declarations"
            } else {
                kind(tree.as_ref(), start, end)
            };
            counts[category] = json!(counts[category].as_u64().unwrap() + 1);
            positions.push(format!("{line}:{column}"));
        }
        locations.insert(file, positions);
    }
    let mut residual_counts = BTreeMap::new();
    for hit in answer["residuals"]["hits"].as_array().into_iter().flatten() {
        *residual_counts
            .entry(strv(hit, "context"))
            .or_insert(0usize) += 1;
    }
    json!({"categories":counts,"locations":locations,"residual_counts":residual_counts,
        "syntax_unavailable":unavailable,
        "unresolved_references":null})
}

// Index locations use byte columns. A bounded page cannot exclude further
// diagnostics in an edited file, even if every visible path is elsewhere.
fn parser_warnings(out: &mut String, parser: &Value, edited: impl Fn(&str) -> bool) {
    use std::fmt::Write;
    if !parser.is_object() {
        out.push_str("\n! Repository parser status unknown");
        return;
    }
    for (label, key, flag) in [
        ("diagnostics", "items", "truncated"),
        (
            "extraction gaps",
            "partial_extraction",
            "coverage_truncated",
        ),
    ] {
        let Some(rows) = parser[key].as_array() else {
            write!(out, "\n! Repository parser {label} unknown").unwrap();
            continue;
        };
        if rows.is_empty() && parser[flag] == false {
            continue;
        }
        let local: Vec<_> = rows
            .iter()
            .filter(|row| edited(strv(row, "path")))
            .collect();
        write!(
            out,
            "\nRepository parser {label}={} · {} in edited files",
            rows.len(),
            local.len()
        )
        .unwrap();
        if parser[flag] != false {
            out.push_str(" shown · page truncated, further overlap unknown");
        }
        for row in local {
            write!(
                out,
                "\n! {}:{}:{} (byte column) {}",
                row["path"],
                row["line"],
                row["column"],
                strv(row, "detail").escape_debug()
            )
            .unwrap();
        }
    }
}

// Keep review evidence separate from the quoted replacement rows. A residual
// is a lexical match outside the plan, even when it occurs in an edited file.
fn preview(out: &mut String, v: &Value, hits: &[Value]) {
    use std::fmt::Write;
    let review = &v["review"];
    let checks = &review["checks"];
    let definition = if checks["definition_in_edits"] == true {
        "definition included"
    } else {
        "definition unchecked"
    };
    write!(
        out,
        "\nChecked saved plan · file hashes={} · edit positions={} · {definition}",
        checks["file_hashes"], checks["edit_positions"]
    )
    .unwrap();
    let scan = &v["residuals"];
    let edited = |path: &str| review["locations"].get(path).is_some();
    let (local, outside): (Vec<_>, Vec<_>) = hits.iter().partition(|hit| edited(strv(hit, "path")));
    out.push_str("\nEdited files · residual scan ");
    match scan["incomplete_edited_files"]
        .as_array()
        .map(Vec::as_slice)
    {
        Some([]) => out.push_str("complete"),
        Some(_) => write!(out, "incomplete for {}", scan["incomplete_edited_files"]).unwrap(),
        None => out.push_str("coverage unknown"),
    }
    if let Some(paths) = review["syntax_unavailable"]
        .as_array()
        .filter(|p| !p.is_empty())
    {
        write!(out, "\n! No syntax hints for edited files {}", json!(paths)).unwrap();
    }
    if scan["hits"].is_array() {
        write!(
            out,
            "\nCollected lexical hits outside edits · {} in edited files · {} elsewhere",
            local.len(),
            outside.len()
        )
        .unwrap();
    }
    for (label, group, limit) in [("edited", &local, local.len()), ("other", &outside, 3)] {
        let mut previous = None;
        for hit in group.iter().take(limit) {
            if previous != Some(&hit["path"]) {
                write!(out, "\n? {label} {}", hit["path"]).unwrap();
                previous = Some(&hit["path"]);
            }
            write!(
                out,
                " {}:{} {}",
                hit["line"],
                hit["column"],
                strv(hit, "context").escape_debug()
            )
            .unwrap();
        }
        if group.len() > limit {
            write!(out, "\n… {} more elsewhere (see JSON)", group.len() - limit).unwrap();
        }
    }
    parser_warnings(out, &review["parser"], edited);
    if let Some(paths) = v["skipped"].as_array() {
        let overlap: Vec<_> = paths
            .iter()
            .filter_map(Value::as_str)
            .filter(|p| edited(p))
            .collect();
        write!(out, "\nRepository index skipped={} · ", paths.len()).unwrap();
        if overlap.is_empty() {
            out.push_str("none in edited files");
        } else {
            write!(out, "edited files skipped {}", json!(overlap)).unwrap();
        }
        write!(out, " · {}", json!(&paths[..paths.len().min(3)])).unwrap();
        if paths.len() > 3 {
            out.push_str(" … (see JSON)");
        }
    }
    out.push_str("\nRepository scan · ");
}

/// Shared text and agent review, after the client validates a native preview.
pub fn render_rename_review(v: &Value) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let scan = &v["residuals"];
    let hits = scan["hits"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let checked = v["review"]["checks"]["saved_plan"] == true;
    if checked {
        preview(&mut out, v, hits);
    } else {
        out.push('\n');
    }
    let mut counts = BTreeMap::new();
    for hit in hits {
        *counts.entry(strv(hit, "context")).or_insert(0usize) += 1;
    }
    if scan["hits"].is_array() {
        write!(out, "residuals={}", hits.len()).unwrap();
    } else {
        out.push_str("residuals unknown");
    }
    for (kind, n) in counts {
        write!(out, " {}={n}", kind.escape_debug()).unwrap();
    }
    if scan["truncated"] == true {
        write!(out, " · Residual scan truncated ({})", scan["limit"]).unwrap();
    }
    if scan["identifier_truncated"] == true {
        out.push_str(" identifier_truncated");
    }
    if scan["skipped"].as_u64().is_some_and(|n| n > 0) {
        write!(out, " skipped={}", scan["skipped"]).unwrap();
    }
    if let Some(skipped) = v
        .get("skipped")
        .filter(|_| !checked || !v["skipped"].is_array())
    {
        write!(out, "\nIndex skipped {skipped}").unwrap();
    }
    out.push_str("\nWarning: Semantic coverage is unknown · Unresolved references unknown");
    for warning in v["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        // The preceding lines already give scope and exact limits. Preserve
        // all other warnings, including those from a newer daemon.
        if warning == SEMANTICS
            || (warning == INDEX_SKIPS && v["skipped"].as_array().is_some_and(|p| !p.is_empty()))
            || (warning == SCAN_LIMITS
                && (scan["truncated"] == true || scan["skipped"].as_u64().is_some_and(|n| n > 0)))
        {
            continue;
        }
        write!(out, "\nWarning: {}", warning.escape_debug()).unwrap();
    }
    out
}
