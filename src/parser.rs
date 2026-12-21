mod behavior;
mod receiver;
use crate::languages::{Language as Dialect, Syntax};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use tree_sitter::{Language, Node, QueryCursor, StreamingIterator};

/// Optional postprocessor. The tree is borrowed only for this call.
/// A dialect can add facts or replace the generic extraction entirely.
pub type Extractor = fn(Node<'_>, &str, &mut Vec<Fact>);

#[derive(Clone)]
pub struct Module {
    pub extract: Option<Extractor>,
    pub id: &'static str,
    pub extensions: &'static [&'static str],
    pub grammar: fn() -> Language,
    pub definitions: &'static [&'static str],
    pub calls: &'static [&'static str],
}
#[derive(Debug)]
pub struct Fact {
    pub kind: &'static str,
    pub name: String,
    pub owner: String,
    pub line: usize,
    pub col: usize,
    pub detail: String,
}
pub(crate) const DETAIL_LIMIT: usize = 320;

fn raw<'a>(n: Node, s: &'a str) -> &'a str {
    &s[n.byte_range()]
}
fn last(expr: &str) -> &str {
    expr.rsplit(['.', ':', '?']).next().unwrap_or("").trim()
}
pub(crate) fn supported(name: &str) -> bool {
    matches!(
        name,
        "definition"
            | "scope"
            | "call"
            | "reference"
            | "import"
            | "binding"
            | "source"
            | "default"
            | "original"
            | "alias"
            | "star"
            | "export"
            | "statement"
            | "published"
            | "callback"
            | "injection"
            | "implementation"
            | "type"
            | "receiver"
            | "member"
            | "ignore"
    ) || name.starts_with("effect.")
        || name.starts_with("model.")
}
pub(crate) const NAME_LIMIT: usize = 180;

fn fact(kind: &'static str, name: &str, node: Node, detail: &str, owner: &str) -> Fact {
    let p = node.start_position();
    Fact {
        kind,
        name: name.chars().take(NAME_LIMIT).collect(),
        owner: owner.into(),
        line: p.row + 1,
        col: p.column + 1,
        detail: detail.chars().take(DETAIL_LIMIT).collect(),
    }
}
fn owner_key(name: &str, node: Node) -> String {
    let p = node.start_position();
    format!(
        "{}@{}:{}",
        name.chars().take(NAME_LIMIT).collect::<String>(),
        p.row + 1,
        p.column + 1
    )
}
#[derive(Default)]
struct Captures {
    facts: HashMap<usize, Vec<Fact>>,
    scopes: HashMap<usize, String>,
    definitions: HashSet<usize>,
}

pub(crate) fn extract(root: Node, s: &str, m: &Dialect, scope: &str) -> Result<Vec<Fact>> {
    let runtime = m.runtime()?;
    let mut captures = Captures::default();
    let mut cursor = QueryCursor::new();
    let mut results = cursor.matches(&runtime.query, root, s.as_bytes());
    let names = runtime.query.capture_names();
    while let Some(hit) = results.next() {
        let get = |key: &str| {
            hit.captures
                .iter()
                .find(|c| names[c.index as usize] == key)
                .map(|c| c.node)
        };
        let value = |key: &str| get(key).map(|v| raw(v, s)).unwrap_or("");
        let spec = value("source").trim_matches(['\'', '"']);
        for c in hit.captures {
            let node = c.node;
            let text = raw(node, s);
            let anchor = if names[c.index as usize] == "definition" {
                get("scope").unwrap_or(node)
            } else {
                node
            };
            let mut emit = |kind, name: &str, detail: &str| {
                captures
                    .facts
                    .entry(anchor.id())
                    .or_default()
                    .push(fact(kind, name, node, detail, ""))
            };
            match names[c.index as usize] {
                "definition" => {
                    if let Some(scope) = get("scope") {
                        captures.scopes.insert(scope.id(), owner_key(text, node));
                    }
                    captures.definitions.insert(node.id());
                    emit("definitions", text, text);
                    if get("type").is_some() {
                        emit("types", text, value("type"))
                    }
                }
                "import" => emit("imports", "", text),
                "reference" => emit("references", text, node.kind()),
                "callback" => emit("callback", text, text),
                "injection" => {
                    let local = get("receiver")
                        .map_or_else(|| text.into(), |obj| format!("{}.{text}", raw(obj, s)));
                    emit(
                        "injection",
                        &local,
                        get("original").map_or(text, |n| raw(n, s)),
                    );
                }
                "published" => emit("published", text, ""),
                "export" => {
                    let Some(statement) = get("statement") else {
                        continue;
                    };
                    if statement.child(1).is_some_and(|n| n.kind() == "type")
                        || node
                            .parent()
                            .and_then(|n| n.child(0))
                            .is_some_and(|n| n.kind() == "type")
                    {
                        continue;
                    }
                    let source = statement
                        .child_by_field_name("source")
                        .map(|n| raw(n, s).trim_matches(['\'', '"']))
                        .unwrap_or("");
                    let original = get("original").map_or(text, |n| raw(n, s));
                    emit("export", text, original);
                    emit("export_source", text, source);
                }
                "star" => emit("reexport", "*", text.trim_matches(['\'', '"'])),
                "binding" | "default" | "alias" => {
                    if get("source").is_some() {
                        emit("package", text, spec)
                    }
                    if get("default").is_some() {
                        emit("default_import", text, spec)
                    }
                    if get("original").is_some() {
                        emit("alias", text, last(value("original")))
                    }
                }
                "call" => {
                    let expr = if let Some(obj) = get("receiver") {
                        format!("{}.{text}", raw(obj, s))
                    } else {
                        text.into()
                    };
                    emit("calls", last(&expr), &expr)
                }
                "member" => emit("member", text, value("receiver")),
                "implementation" => {
                    for name in text
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .filter(|v| !v.is_empty() && !matches!(*v, "implements" | "extends"))
                    {
                        emit("implementations", name, text)
                    }
                }
                k if k.starts_with("effect.") => emit("effect", &k[7..], text),
                k if k.starts_with("model.") => emit("model", &k[6..], text),
                _ => {}
            }
        }
    }
    anyhow::ensure!(
        !cursor.did_exceed_match_limit(),
        "language query match limit"
    );
    let mut out = vec![];
    let analyzer = runtime
        .analyzer
        .as_ref()
        .filter(|_| root.parent().is_none());
    let mut owners = Vec::new();
    let mut visitor = Visitor {
        source: s,
        syntax: &m.package.syntax,
        effects: &m.package.effects,
        meta: &m.package.meta,
        captures,
        classes: receiver::Classes::default(),
        bindings: Default::default(),
        out: &mut out,
        owners: analyzer.map(|_| &mut owners),
    };
    visitor.visit(root, scope, 0);
    if let Some(analyzer) = analyzer {
        analyzer.append(s, &owners, &mut out)?;
    }
    Ok(out)
}

struct Visitor<'a> {
    source: &'a str,
    syntax: &'a Syntax,
    effects: &'a crate::languages::Effects,
    meta: &'a crate::languages::Manifest,
    captures: Captures,
    classes: receiver::Classes,
    bindings: behavior::Bindings,
    out: &'a mut Vec<Fact>,
    owners: Option<&'a mut Vec<(std::ops::Range<usize>, String)>>,
}
impl Visitor<'_> {
    fn visit(&mut self, n: Node, scope: &str, depth: usize) {
        let s = self.source;
        let m = self.syntax;
        let k = n.kind();
        let mut owner = self
            .captures
            .scopes
            .remove(&n.id())
            .unwrap_or_else(|| scope.to_owned());
        if let Some(items) = self.captures.facts.remove(&n.id()) {
            for mut f in items {
                f.owner = scope.to_owned();
                self.out.push(f);
            }
        }
        let js = self.meta.family == "ecmascript";
        if js && depth <= 256 {
            self.bindings.record(n, s);
            self.bindings.describe(n, s, scope, self.effects, self.out);
        }
        let mut add = |kind, name: &str, node: Node, detail: &str| {
            self.out.push(fact(kind, name, node, detail, scope))
        };
        if depth > 256 {
            add("coverage", "incomplete", n, "extraction depth bound");
            return;
        }
        if n.is_error() || n.is_missing() {
            add("diagnostics", "incomplete", n, "syntax error");
            return;
        }
        if matches!(
            k,
            "comment" | "line_comment" | "block_comment" | "string_literal" | "string_content"
        ) {
            return;
        }
        let field = |key: &str| n.child_by_field_name(key);
        if m.definitions.iter().any(|v| v == k) {
            if let Some(id) = field("name") {
                let name = raw(id, s);
                let header =
                    field("body").map_or(raw(n, s), |b| &s[n.start_byte()..b.start_byte()]);
                add("definitions", name, id, header.lines().next().unwrap_or(k));
                let p = id.start_position();
                // Calls made while initializing a regular local belong to the
                // enclosing function. A named arrow has its own execution scope.
                if !self.meta.value_nodes.iter().any(|v| v == k)
                    || field("value")
                        .is_some_and(|v| self.meta.function_values.iter().any(|x| x == v.kind()))
                {
                    owner = format!("{}@{}:{}", name, p.row + 1, p.column + 1);
                }
                if let Some(t) = field("return_type")
                    .or_else(|| field("type"))
                    .or_else(|| field("returns"))
                {
                    add("types", name, id, raw(t, s));
                }
            }
        }
        if m.calls.iter().any(|v| v == k) {
            let f = field("function")
                .or_else(|| field("constructor"))
                .or_else(|| field("macro"))
                .or_else(|| field("type"));
            let expr = f.map_or("?", |v| raw(v, s));
            let kind = if js && self.bindings.callback(n, expr) {
                "parameter_call"
            } else {
                "calls"
            };
            add(kind, last(expr), f.unwrap_or(n), expr);
            if self.meta.family == "ecmascript" && expr.starts_with("this") {
                if let Some(target) = self.classes.target(n, s) {
                    add("this_target", last(expr), f.unwrap_or(n), target);
                }
            }
        }
        if m.references.iter().any(|v| v == k)
            && !self.captures.definitions.contains(&n.id())
            && !n.parent().is_some_and(|p| {
                m.definitions.iter().any(|v| v == p.kind())
                    && p.child_by_field_name("name") == Some(n)
            })
        {
            add("references", raw(n, s), n, k);
        }
        if owner != scope {
            if let Some(owners) = &mut self.owners {
                owners.push((n.byte_range(), owner.clone()));
            }
        }
        let mut cursor = n.walk();
        for c in n
            .children(&mut cursor)
            .filter(|c| c.is_named() || c.is_missing())
        {
            self.visit(c, &owner, depth + 1)
        }
    }
}

pub(crate) fn bind(facts: &mut Vec<Fact>) {
    let packages: std::collections::BTreeSet<_> = facts
        .iter()
        .filter(|f| f.kind == "package")
        .map(|f| f.name.clone())
        .collect();
    let aliases: std::collections::BTreeMap<_, _> = facts
        .iter()
        .filter(|f| f.kind == "alias")
        .map(|f| (f.name.clone(), f.detail.clone()))
        .collect();
    crate::bindings::bind_callbacks(facts);
    crate::bindings::bind_exports(facts, &aliases);
    if !aliases.is_empty() || !packages.is_empty() {
        for fact in facts {
            if fact.kind == "calls" && fact.name == fact.detail {
                if packages.contains(&fact.name) {
                    fact.kind = "imported";
                }
                if let Some(target) = aliases.get(&fact.name) {
                    fact.name.clone_from(target);
                }
            }
        }
    }
}
