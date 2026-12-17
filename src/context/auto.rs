//! Plan excerpts only after the file passed the normal indexed-source checks.
use super::*;
use crate::languages;
use std::{collections::BTreeSet, ops::Range};
use tree_sitter::{Point, Tree};

const MAX_SPAN: usize = 2 * MAX_LINES as usize + 1;

fn callee(at: &Value) -> Option<&str> {
    if at.get("match").is_some() {
        at["detail"].as_str()
    } else {
        at["via"].as_str()
    }
}

// Positions in parser facts are 1-based UTF-8 byte coordinates. Use the
// language's call kinds so parentheses in comments and strings are harmless.
fn expression(
    source: &str,
    tree: Option<&Tree>,
    calls: &[String],
    at: &Value,
    import: bool,
) -> Option<Range<usize>> {
    let point = Point::new(
        (at["line"].as_u64()? as usize).checked_sub(1)?,
        (at["column"].as_u64()? as usize).checked_sub(1)?,
    );
    // A receiver may itself be a call. Cover the indexed callee so
    // client().save(...) selects save's arguments, not just client().
    let mut end = point;
    if let Some(expr) = callee(at) {
        if let Some((prefix, last)) = expr.rsplit_once('\n') {
            end.row += prefix.matches('\n').count() + 1;
            end.column = last.len();
        } else {
            end.column += expr.len();
        }
    }
    let clipped = callee(at).is_some_and(|s| s.chars().count() == crate::parser::DETAIL_LIMIT);
    let mut node = tree?.root_node().descendant_for_point_range(point, end)?;
    let mut fallback = None;
    loop {
        let kind = node.kind();
        if matches!(
            kind,
            "import_statement" | "import_from_statement" | "use_declaration"
        ) || (!import && calls.iter().any(|k| k == kind))
        {
            // The stored prefix can end inside an earlier call in a chain.
            // Use the full callee from the verified source before accepting it.
            let matches = !clipped
                || node.child_by_field_name("function").is_none_or(|f| {
                    let full = &source[f.byte_range()];
                    full.starts_with(callee(at).unwrap())
                        && full.rsplit(['.', ':', '?']).next().unwrap_or("").trim()
                            == strv(at, "name")
                });
            if matches {
                return Some(node.start_position().row..node.end_position().row + 1);
            }
        }
        // A non-call reference can still be part of a multiline expression.
        if !import
            && (kind.ends_with("_expression")
                || matches!(kind, "assignment" | "attribute" | "binary_operator"))
        {
            fallback = Some(node.start_position().row..node.end_position().row + 1);
        }
        if kind.contains("function") || kind.contains("block") {
            break;
        }
        let Some(parent) = node.parent() else { break };
        node = parent;
    }
    fallback
}

fn fits(lines: &[&str], span: Range<usize>) -> bool {
    span.len() <= MAX_SPAN
        && lines
            .get(span)
            .is_some_and(|s| s.iter().map(|l| l.len()).sum::<usize>() <= WINDOW_BYTES)
}

pub(super) fn attach(
    graph: &Graph<'_>,
    path: &str,
    source: &str,
    lines: &[&str],
    mut rows: Vec<&mut Value>,
    ambiguous_refs: bool,
    remaining: &mut usize,
) -> Result<()> {
    let lang = languages::for_path(graph.modules, path);
    let tree = lang
        .filter(|l| l.parses())
        .and_then(|l| l.tree(source).ok());
    let calls = lang.map_or(&[][..], |l| l.package.syntax.calls.as_slice());
    let aliases = graph.rows("alias", "", Some((path, "<module>")), 256)?;
    let mut plans = Vec::new();
    for row in &mut rows {
        let at = site(row);
        let line = match_line(row);
        if line == 0 || line > lines.len() {
            row["context"] = json!({"unavailable":"missing line"});
            continue;
        }
        let start = (at["line"].as_u64().unwrap_or(1) as usize).saturating_sub(1);
        let mut span = expression(source, tree.as_ref(), calls, at, false)
            .filter(|s| s.contains(&(line - 1)) && fits(lines, s.clone()))
            .unwrap_or(start..line);
        if !fits(lines, span.clone()) {
            span = line - 1..line;
        }
        if ambiguous_refs
            || matches!(strv(row, "match"), "name" | "unresolved-import")
            || row["evidence"] == "unknown"
        {
            let wider = span.start.saturating_sub(2)..(span.end + 2).min(lines.len());
            if fits(lines, wider.clone()) {
                span = wider;
            }
        }
        let local = callee(at).or_else(|| (at["detail"] == "identifier").then(|| strv(at, "name")));
        let mut extra = None;
        if let Some(alias) = aliases.iter().find(|a| a["name"].as_str() == local) {
            let n = alias["line"].as_u64().unwrap() as usize;
            if n > 0 && n <= lines.len() {
                let import = expression(source, tree.as_ref(), calls, alias, true)
                    .filter(|s| fits(lines, s.clone()))
                    .unwrap_or(n - 1..n);
                extra = Some(import);
            }
        }
        plans.push((row, span, extra));
    }
    let spans = plans
        .iter_mut()
        .flat_map(|(_, span, extra)| std::iter::once(span).chain(extra))
        .collect();
    merge(lines, spans);
    let mut seen = BTreeSet::new();
    for (row, span, extra) in plans {
        let mut emit = |span: Range<usize>, import: bool| -> SourceResult<Value> {
            // Include the nested field and comma in the same allowance.
            let start = span.start;
            let value = if seen.contains(&start) {
                json!({"shared":start + 1})
            } else {
                excerpt(start, &lines[span])?
            };
            let overhead = if import { r#","import":"#.len() } else { 0 };
            charge(&value, overhead, remaining)?;
            seen.insert(start);
            Ok(value)
        };
        let extra = extra.filter(|s| s.start != span.start);
        let mut context = emit(span, false);
        if let (Ok(value), Some(import)) = (&mut context, extra) {
            if let Ok(evidence) = emit(import, true) {
                value["import"] = evidence;
            }
        }
        row["context"] = context.unwrap_or_else(|reason| json!({"unavailable":reason}));
    }
    Ok(())
}

// The start line uniquely identifies an emitted window within this file.
// Coalesce overlapping ranges only while the whole union fits.
fn merge(lines: &[&str], mut spans: Vec<&mut Range<usize>>) {
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut rest = spans.as_mut_slice();
    while let Some(first) = rest.first() {
        let mut union = (**first).clone();
        let mut count = 1;
        for next in &rest[1..] {
            let extended = union.start..union.end.max(next.end);
            if next.start >= union.end || !fits(lines, extended.clone()) {
                break;
            }
            union = extended;
            count += 1;
        }
        for span in &mut rest[..count] {
            **span = union.clone();
        }
        rest = &mut rest[count..];
    }
}

// Filters, ranking and --expand can hide the row carrying a shared window.
// Move its lines to the first surviving use before any budget cuts a prefix.
#[derive(Default)]
pub struct Shared(BTreeMap<(String, u64), Value>);

impl Shared {
    pub fn take(rows: &mut [Value]) -> Self {
        let mut windows = Self::default();
        if !rows.iter().any(|r| {
            r["context"]["shared"].is_number() || r["context"]["import"]["shared"].is_number()
        }) {
            return windows;
        }
        for row in rows {
            visit(row, |key, window| {
                let fields = window.as_object_mut().unwrap();
                if let Some(lines) = fields.remove("lines") {
                    fields.remove("start_line");
                    fields.insert("shared".into(), json!(key.1));
                    windows.0.insert(key, lines);
                }
            });
        }
        windows
    }

    pub fn restore(mut self, rows: &mut [Value]) {
        if self.0.is_empty() {
            return;
        }
        for row in rows {
            visit(row, |key, window| {
                if let Some(lines) = self.0.remove(&key) {
                    window.as_object_mut().unwrap().remove("shared");
                    window["start_line"] = json!(key.1);
                    window["lines"] = lines;
                }
            });
        }
    }
}

fn visit(row: &mut Value, mut f: impl FnMut((String, u64), &mut Value)) {
    let path = strv(site(row), "path").to_owned();
    let Some(context) = row.get_mut("context") else {
        return;
    };
    let mut apply = |w: &mut Value| {
        if let Some(start) = w["start_line"].as_u64().or_else(|| w["shared"].as_u64()) {
            f((path.clone(), start), w);
        }
    };
    apply(context);
    if let Some(import) = context.get_mut("import") {
        apply(import);
    }
}
