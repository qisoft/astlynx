use anyhow::Result;
use tree_sitter::{Language, Node, Parser};

/// Optional postprocessor. The tree is borrowed only for this call.
/// A dialect can add facts or replace the generic extraction entirely.
pub type Extractor = fn(Node<'_>, &str, &mut Vec<Fact>);

pub struct Module {
    pub extract: Option<Extractor>,
    pub id: &'static str,
    pub extensions: &'static [&'static str],
    pub grammar: fn() -> Language,
    pub definitions: &'static [&'static str],
    pub calls: &'static [&'static str],
}
pub fn modules() -> Vec<Module> {
    let js = &[
        "function_declaration",
        "generator_function_declaration",
        "class_declaration",
        "method_definition",
        "variable_declarator",
        "interface_declaration",
        "type_alias_declaration",
        "enum_declaration",
        "method_signature",
        "abstract_class_declaration",
    ][..];
    vec![
        Module {
            extract: None,
            id: "typescript",
            extensions: &["ts", "mts", "cts"],
            grammar: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            definitions: js,
            calls: &["call_expression", "new_expression"],
        },
        Module {
            extract: None,
            id: "typescriptreact",
            extensions: &["tsx"],
            grammar: || tree_sitter_typescript::LANGUAGE_TSX.into(),
            definitions: js,
            calls: &["call_expression", "new_expression"],
        },
        Module {
            extract: None,
            id: "javascript",
            extensions: &["js", "jsx", "cjs", "mjs"],
            grammar: || tree_sitter_javascript::LANGUAGE.into(),
            definitions: js,
            calls: &["call_expression", "new_expression"],
        },
        Module {
            extract: None,
            id: "rust",
            extensions: &["rs"],
            grammar: || tree_sitter_rust::LANGUAGE.into(),
            definitions: &[
                "function_item",
                "function_signature_item",
                "struct_item",
                "trait_item",
                "enum_item",
                "type_item",
                "mod_item",
                "const_item",
            ],
            calls: &["call_expression", "macro_invocation"],
        },
        Module {
            extract: None,
            id: "python",
            extensions: &["py", "pyi"],
            grammar: || tree_sitter_python::LANGUAGE.into(),
            definitions: &["function_definition", "class_definition"],
            calls: &["call"],
        },
        Module {
            extract: None,
            id: "csharp",
            extensions: &["cs"],
            grammar: || tree_sitter_c_sharp::LANGUAGE.into(),
            definitions: &[
                "class_declaration",
                "interface_declaration",
                "method_declaration",
                "constructor_declaration",
                "struct_declaration",
                "record_declaration",
                "property_declaration",
                "local_function_statement",
            ],
            calls: &["invocation_expression", "object_creation_expression"],
        },
    ]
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
fn raw<'a>(n: Node, s: &'a str) -> &'a str {
    &s[n.byte_range()]
}
fn last(expr: &str) -> &str {
    expr.rsplit(['.', ':', '?']).next().unwrap_or("").trim()
}
pub(crate) fn visit(n: Node, s: &str, m: &Module, scope: &str, out: &mut Vec<Fact>, depth: usize) {
    let k = n.kind();
    let mut owner = scope.to_owned();
    let mut add = |kind, name: &str, node: Node, detail: &str| {
        let p = node.start_position();
        out.push(Fact {
            kind,
            name: name.chars().take(180).collect(),
            owner: scope.into(),
            line: p.row + 1,
            col: p.column + 1,
            detail: detail.chars().take(320).collect(),
        });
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
    if m.definitions.contains(&k) {
        if let Some(id) = field("name") {
            let name = raw(id, s);
            let header = field("body").map_or(raw(n, s), |b| &s[n.start_byte()..b.start_byte()]);
            add("definitions", name, id, header.lines().next().unwrap_or(k));
            let p = id.start_position();
            // Calls made while initializing a regular local belong to the
            // enclosing function. A named arrow has its own execution scope.
            if k != "variable_declarator"
                || field("value").is_some_and(|v| {
                    matches!(
                        v.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    )
                })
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
    if matches!(k,"import_statement"|"import_from_statement"|"use_declaration"|"using_directive"|"export_statement" if k!="export_statement" || field("source").is_some())
    {
        add("imports", "", n, raw(n, s));
    }
    if matches!(
        k,
        "extends_clause"
            | "implements_clause"
            | "base_list"
            | "class_heritage"
            | "superclasses"
            | "trait_bounds"
    ) || (k == "argument_list" && n.parent().is_some_and(|p| p.kind() == "class_definition"))
        || (k == "impl_item" && field("trait").is_some())
    {
        let t = field("trait").unwrap_or(n);
        for name in raw(t, s)
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|x| !x.is_empty() && !matches!(*x, "implements" | "extends"))
        {
            add(
                "implementations",
                name,
                t,
                raw(n, s).lines().next().unwrap_or(""),
            );
        }
    }
    if k == "export_statement" && n.child(1).is_some_and(|token| token.kind() == "*") {
        if let Some(source) = field("source") {
            add(
                "reexport",
                "*",
                source,
                raw(source, s).trim_matches(['\'', '"']),
            );
        }
    }
    if k == "import_statement" && matches!(m.id, "typescript" | "typescriptreact" | "javascript") {
        if let Some(source) = field("source") {
            let spec = raw(source, s).trim_matches(['\'', '"']);
            let mut cursor = n.walk();
            for clause in n
                .named_children(&mut cursor)
                .filter(|v| v.kind() == "import_clause")
            {
                let mut children = clause.walk();
                for child in clause.named_children(&mut children) {
                    match child.kind() {
                        "identifier" => {
                            add("package", raw(child, s), child, spec);
                            add("default_import", raw(child, s), child, spec);
                        }
                        "named_imports" => {
                            let mut imports = child.walk();
                            for item in child.named_children(&mut imports) {
                                if let Some(local) = item
                                    .child_by_field_name("alias")
                                    .or_else(|| item.child_by_field_name("name"))
                                {
                                    add("package", raw(local, s), local, spec);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if matches!(k, "import_specifier" | "aliased_import" | "use_as_clause") && scope == "<module>" {
        if let (Some(alias), Some(original)) =
            (field("alias"), field("name").or_else(|| field("path")))
        {
            add("alias", raw(alias, s), alias, last(raw(original, s)));
        }
    }
    if m.calls.contains(&k) {
        let f = field("function")
            .or_else(|| field("constructor"))
            .or_else(|| field("macro"))
            .or_else(|| field("type"));
        let expr = f.map_or("?", |v| raw(v, s));
        add("calls", last(expr), f.unwrap_or(n), expr);
    }
    if matches!(k, "assert_statement" | "assert_expression") {
        add("effect", "invariant.check", n, raw(n, s));
    }
    if matches!(
        k,
        "member_access_expression" | "attribute" | "member_expression"
    ) && matches!(
        raw(n, s),
        "DateTime.Now" | "DateTime.UtcNow" | "DateTimeOffset.UtcNow"
    ) {
        add("model", "time", n, raw(n, s));
    }
    let effect = match k {
        "update_expression" => "mutation.increment",
        "augmented_assignment" | "augmented_assignment_expression" | "compound_assignment_expr" => {
            "mutation.compound"
        }
        "postfix_unary_expression" | "prefix_unary_expression"
            if raw(n, s).contains("++") || raw(n, s).contains("--") =>
        {
            "mutation.increment"
        }
        "assignment_expression" | "assignment" => {
            let op = field("operator").map(|v| raw(v, s)).unwrap_or("=");
            if op == "=" {
                "mutation.assign"
            } else {
                "mutation.compound"
            }
        }
        "raise_statement" | "throw_statement" | "throw_expression" | "try_expression" => "error",
        _ => "",
    };
    if !effect.is_empty() {
        add("effect", effect, n, raw(n, s));
    }
    if matches!(
        k,
        "identifier"
            | "type_identifier"
            | "property_identifier"
            | "field_identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
    ) && !n.parent().is_some_and(|p| {
        m.definitions.contains(&p.kind()) && p.child_by_field_name("name") == Some(n)
    }) {
        add("references", raw(n, s), n, k);
    }
    let mut cursor = n.walk();
    for c in n
        .children(&mut cursor)
        .filter(|c| c.is_named() || c.is_missing())
    {
        visit(c, s, m, &owner, out, depth + 1)
    }
}
pub fn parse(m: &Module, s: &str) -> Result<Vec<Fact>> {
    let mut parser = Parser::new();
    parser.set_language(&(m.grammar)())?;
    let tree = parser
        .parse(s, None)
        .ok_or_else(|| anyhow::anyhow!("parse aborted"))?;
    let mut facts = vec![];
    visit(tree.root_node(), s, m, "<module>", &mut facts, 0);
    // Separate grammar recovery from actual syntax errors. Retain the
    // locations of partial extraction even when the second parser accepts.
    if facts.iter().any(|f| f.kind == "diagnostics") {
        let ty = match m.id {
            "typescript" => Some(oxc_span::SourceType::ts()),
            "typescriptreact" => Some(oxc_span::SourceType::tsx()),
            _ => None,
        };
        if let Some(ty) = ty {
            let arena = oxc_allocator::Allocator::default();
            let check = oxc_parser::Parser::new(&arena, s, ty).parse();
            if !check.panicked && check.errors.is_empty() {
                for f in facts.iter_mut().filter(|f| f.kind == "diagnostics") {
                    f.kind = "coverage";
                    f.detail = "Tree-sitter recovery; Oxc accepted syntax".into();
                }
            }
        }
    }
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
    if !aliases.is_empty() || !packages.is_empty() {
        for fact in &mut facts {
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
    if let Some(extract) = m.extract {
        extract(tree.root_node(), s, &mut facts);
    }
    Ok(facts)
}
