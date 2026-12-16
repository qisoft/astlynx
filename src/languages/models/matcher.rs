//! Join resolved Oxc references to the original Tree-sitter call sites by byte offset.
use super::*;
use oxc_ast::{ast::*, AstKind};
use oxc_semantic::{Semantic, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, SourceType};
use parser::Fact;
use std::collections::{HashMap, HashSet};

fn symbol(semantic: &Semantic, expr: &Expression) -> Option<SymbolId> {
    let Expression::Identifier(id) = expr else {
        return None;
    };
    semantic
        .scoping()
        .get_reference(id.reference_id.get()?)
        .symbol_id()
}

// Assigning to a member writes the property while Oxc sees a read of
// the base binding. Reject that binding throughout the file.
fn ambiguous(semantic: &Semantic, id: SymbolId) -> bool {
    let scope = semantic.scoping();
    !scope.symbol_redeclarations(id).is_empty()
        || scope.get_resolved_references(id).any(|r| {
            if r.is_write() {
                return true;
            }
            let nodes = semantic.nodes();
            let span = nodes.kind(r.node_id()).span();
            for parent in nodes.ancestor_kinds(r.node_id()) {
                match parent {
                    AstKind::StaticMemberExpression(_)
                    | AstKind::ComputedMemberExpression(_)
                    | AstKind::ParenthesizedExpression(_) => continue,
                    AstKind::AssignmentExpression(a) => {
                        return a.left.span().contains_inclusive(span)
                    }
                    AstKind::UpdateExpression(_) => return true,
                    AstKind::UnaryExpression(u) => return u.operator.is_delete(),
                    _ => return false,
                }
            }
            false
        })
}

fn origin<'a>(
    semantic: &Semantic<'a>,
    call: &CallExpression<'a>,
    invalid: &HashSet<SymbolId>,
) -> Option<(&'a str, String, Receiver, &'a str)> {
    let Expression::StaticMemberExpression(method) = &call.callee else {
        return None;
    };
    let (base, delegate) = match &method.object {
        Expression::StaticMemberExpression(field) => (&field.object, true),
        base => (base, false),
    };
    let id = symbol(semantic, base)?;
    if invalid.contains(&id) {
        return None;
    }
    let (import, receiver) = match semantic.symbol_declaration(id).kind() {
        AstKind::VariableDeclarator(var) => {
            if !var.kind.is_const()
                || !matches!(var.id.kind, BindingPatternKind::BindingIdentifier(_))
            {
                return None;
            }
            let Expression::NewExpression(new) = var.init.as_ref()? else {
                return None;
            };
            (
                symbol(semantic, &new.callee)?,
                if delegate {
                    Receiver::Delegate
                } else {
                    Receiver::Instance
                },
            )
        }
        _ if !delegate => (id, Receiver::Static),
        _ => return None,
    };
    if invalid.contains(&import) {
        return None;
    }
    let specifier = semantic.symbol_declaration(import);
    let export = match specifier.kind() {
        AstKind::ImportSpecifier(spec) if spec.import_kind.is_value() => {
            spec.imported.name().to_string()
        }
        AstKind::ImportDefaultSpecifier(_) => "default".to_owned(),
        _ => return None,
    };
    let AstKind::ImportDeclaration(decl) = semantic.nodes().parent_kind(specifier.id()) else {
        return None;
    };
    if decl.import_kind.is_type() || decl.phase.is_some() {
        return None;
    }
    Some((
        decl.source.value.as_str(),
        export,
        receiver,
        method.property.name.as_str(),
    ))
}

// Only accept literal, unambiguous object shapes. Spreads or computed keys
// can replace an apparent increment before the database sees it.
fn fields<'a>(expr: &'a Expression<'a>) -> Option<BTreeMap<String, &'a Expression<'a>>> {
    let Expression::ObjectExpression(obj) = expr else {
        return None;
    };
    let mut fields = BTreeMap::new();
    for property in &obj.properties {
        let ObjectPropertyKind::ObjectProperty(p) = property else {
            return None;
        };
        if p.computed
            || p.method
            || fields
                .insert(p.key.static_name()?.into_owned(), &p.value)
                .is_some()
        {
            return None;
        }
    }
    Some(fields)
}

fn increment(call: &CallExpression, key: &str) -> Option<bool> {
    let args = fields(call.arguments.first()?.as_expression()?)?;
    let data = fields(args.get(key)?)?;
    Some(
        data.values()
            .any(|value| fields(value).is_some_and(|obj| obj.contains_key("increment"))),
    )
}

impl Registry {
    pub(in crate::languages) fn annotate(
        &self,
        validator: &str,
        source: &str,
        facts: &mut Vec<Fact>,
    ) {
        if !self.0.iter().any(|p| source.contains(&p.manifest.module))
            || facts
                .iter()
                .any(|f| matches!(f.kind, "diagnostics" | "coverage"))
        {
            return;
        }
        let ty = match validator {
            "ts" => SourceType::ts(),
            "tsx" => SourceType::tsx(),
            _ => SourceType::jsx(),
        };
        let arena = oxc_allocator::Allocator::default();
        let parsed = oxc_parser::Parser::new(&arena, source, ty).parse();
        if parsed.panicked || !parsed.errors.is_empty() {
            return;
        }
        let built = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .build(&parsed.program);
        if !built.errors.is_empty() {
            return;
        }
        let semantic = built.semantic;
        let scope = semantic.scoping();
        let invalid: HashSet<_> = scope
            .symbol_ids()
            .filter(|&id| ambiguous(&semantic, id))
            .collect();
        let lines: Vec<_> = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let calls: HashMap<_, _> = facts
            .iter()
            .enumerate()
            .filter(|(_, f)| f.kind == "calls")
            .filter_map(|(i, f)| {
                Some((
                    (
                        lines.get(f.line.checked_sub(1)?)? + f.col.checked_sub(1)?,
                        f.detail.len(),
                    ),
                    i,
                ))
            })
            .collect();
        for node in semantic.nodes().iter() {
            let AstKind::CallExpression(call) = node.kind() else {
                continue;
            };
            let Some((module, export, receiver, method)) = origin(&semantic, call, &invalid) else {
                continue;
            };
            let span = call.callee.span();
            let Some(&idx) = calls.get(&(span.start as usize, span.size() as usize)) else {
                continue;
            };
            let site = &facts[idx];
            if site.detail != span.source_text(source) {
                continue;
            }
            let Some((pack, rule)) = self
                .0
                .iter()
                .filter(|p| p.manifest.module == module && p.manifest.export == export)
                .find_map(|p| {
                    p.manifest
                        .rules
                        .iter()
                        .find(|r| r.receiver == receiver && r.methods.iter().any(|m| m == method))
                        .map(|r| (p, r))
                })
            else {
                continue;
            };
            let mut effects = rule.effects.clone();
            if rule
                .increment_in
                .as_deref()
                .and_then(|field| increment(call, field))
                == Some(true)
            {
                effects.push("mutation.increment".into());
            }
            facts.push(Fact {
                kind: "library_model",
                name: pack.manifest.id.clone(),
                owner: site.owner.clone(),
                line: site.line,
                col: site.col,
                detail: json!({"expr":site.detail,"effects":effects}).to_string(),
            });
        }
    }
}
