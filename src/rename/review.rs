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
    let def = &answer["definition"];
    for (path, doc) in &rename.documents {
        let file = path.strip_prefix(root).unwrap().to_str().unwrap();
        let tree = languages::for_path(modules, file).and_then(|l| l.tree(&doc.before).ok());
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
        "unresolved_references":null})
}
