//! One parsed JS/TS file with exact lexical bindings. Text always matches the
//! indexed blob, so positions agree with graph facts.
use crate::{context, graph::Graph, languages};
use anyhow::Result;
use oxc_allocator::Allocator;
use oxc_ast::{ast::*, AstKind};
use oxc_semantic::{NodeId, Semantic, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, SourceType, Span};
use rusqlite::OptionalExtension;
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
};

/// A property name that is only known at run time.
const ANY: &str = "*";
/// Functions that write properties of their first argument.
const WRITERS: &[&str] = &[
    "Object.assign",
    "Object.defineProperty",
    "Object.defineProperties",
    "Reflect.set",
];

pub(super) const MAX_UNITS: usize = 48;

/// Arenas outlive every unit that borrows from them.
pub(crate) struct Pool(Vec<(Allocator, OnceCell<String>)>);
impl Pool {
    pub fn new() -> Self {
        Self((0..MAX_UNITS).map(|_| Default::default()).collect())
    }
}

pub(crate) struct Unit<'a> {
    pub path: String,
    pub text: &'a str,
    pub sem: Semantic<'a>,
    pub program: &'a Program<'a>,
    lines: Vec<u32>,
    shapes: OnceCell<HashMap<Span, NodeId>>,
    names: OnceCell<HashMap<u32, NodeId>>,
    statements: OnceCell<Vec<Span>>,
    assigned: OnceCell<HashSet<&'a str>>,
}

impl<'a> Unit<'a> {
    fn parse(path: &str, text: &'a str, arena: &'a Allocator) -> Option<Self> {
        let ext = Path::new(path).extension()?.to_str()?;
        let ty = match ext {
            "ts" | "mts" | "cts" => SourceType::ts(),
            "tsx" => SourceType::tsx(),
            _ => SourceType::jsx(),
        };
        let parsed = oxc_parser::Parser::new(arena, text, ty).parse();
        if parsed.panicked {
            return None;
        }
        let program: &'a Program<'a> = arena.alloc(parsed.program);
        let sem = SemanticBuilder::new().build(program).semantic;
        let lines = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1))
            .collect();
        Some(Self {
            path: path.into(),
            text,
            sem,
            program,
            lines,
            shapes: OnceCell::new(),
            names: OnceCell::new(),
            statements: OnceCell::new(),
            assigned: OnceCell::new(),
        })
    }

    /// A refused write throws here. Modules and classes are strict, and a file
    /// or a function can ask for it.
    pub fn strict(&self, at: Span) -> bool {
        let asks = |all: &[Directive]| all.iter().any(|d| d.directive == "use strict");
        let program = self.program;
        let module = [".mjs", ".mts"].iter().any(|end| self.path.ends_with(end))
            || program.body.iter().any(|s| s.is_module_declaration());
        let around = |span: Span| span.contains_inclusive(at);
        module
            || asks(&program.directives)
            || self.sem.nodes().iter().any(|n| match n.kind() {
                AstKind::Class(c) => around(c.span),
                AstKind::Function(f) => {
                    around(f.span) && f.body.as_ref().is_some_and(|b| asks(&b.directives))
                }
                AstKind::ArrowFunctionExpression(f) => around(f.span) && asks(&f.body.directives),
                _ => false,
            })
    }

    /// 1-based line and byte column, as in graph facts.
    pub fn pos(&self, offset: u32) -> (usize, usize) {
        let line = self.lines.partition_point(|&start| start <= offset);
        (line, (offset - self.lines[line - 1]) as usize + 1)
    }
    pub fn line(&self, offset: u32) -> usize {
        self.pos(offset).0
    }
    pub fn offset(&self, line: usize, column: usize) -> Option<u32> {
        let start = *self.lines.get(line.checked_sub(1)?)?;
        Some(start + column.checked_sub(1)? as u32)
    }
    pub fn line_text(&self, line: usize) -> &'a str {
        let start = self.lines[line - 1] as usize;
        let end = self
            .lines
            .get(line)
            .map_or(self.text.len(), |&n| n as usize - 1);
        self.text[start..end.max(start)].trim_end_matches('\r')
    }
    pub fn slice(&self, span: Span) -> &'a str {
        &self.text[span.start as usize..span.end as usize]
    }

    pub fn symbol(&self, id: &IdentifierReference) -> Option<SymbolId> {
        let scope = self.sem.scoping();
        scope.get_reference(id.reference_id.get()?).symbol_id()
    }
    pub fn declaration(&self, id: SymbolId) -> (NodeId, AstKind<'a>) {
        let node = self.sem.scoping().symbol_declaration(id);
        (node, self.sem.nodes().kind(node))
    }
    /// The function or object expression with this exact span.
    pub fn shape(&self, span: Span) -> Option<NodeId> {
        self.shapes
            .get_or_init(|| {
                self.sem
                    .nodes()
                    .iter()
                    .filter(|n| {
                        matches!(
                            n.kind(),
                            AstKind::ArrowFunctionExpression(_)
                                | AstKind::Function(_)
                                | AstKind::ObjectExpression(_)
                                | AstKind::ArrayExpression(_)
                                | AstKind::NewExpression(_)
                        )
                    })
                    .map(|n| (n.kind().span(), n.id()))
                    .collect()
            })
            .get(&span)
            .copied()
    }
    /// Export and variable statements, which wrap other declarations.
    pub fn statements(&self) -> &[Span] {
        self.statements.get_or_init(|| {
            self.sem
                .nodes()
                .iter()
                .filter(|n| {
                    matches!(
                        n.kind(),
                        AstKind::ExportNamedDeclaration(_)
                            | AstKind::ExportDefaultDeclaration(_)
                            | AstKind::VariableDeclaration(_)
                    )
                })
                .map(|n| n.kind().span())
                .collect()
        })
    }
    /// Nodes by the offset of the name they use or declare.
    pub fn names(&self) -> &HashMap<u32, NodeId> {
        self.names.get_or_init(|| {
            let mut out = HashMap::new();
            for n in self.sem.nodes().iter() {
                let at = match n.kind() {
                    AstKind::IdentifierReference(id) => {
                        out.insert(id.span.start, n.id());
                        continue;
                    }
                    AstKind::BindingIdentifier(id) => id.span.start,
                    AstKind::StaticMemberExpression(m) => m.property.span.start,
                    AstKind::PrivateFieldExpression(m) => m.field.span.start,
                    AstKind::BindingProperty(p) => p.key.span().start,
                    AstKind::ImportSpecifier(s) => {
                        out.insert(s.imported.span().start, n.id());
                        continue;
                    }
                    AstKind::ExportSpecifier(s) => s.local.span().start,
                    _ => continue,
                };
                out.entry(at).or_insert(n.id());
            }
            out
        })
    }
    /// Names of properties that the file writes or deletes anywhere. ANY stands
    /// for a name that is only known at run time.
    fn assigned(&self) -> &HashSet<&'a str> {
        self.assigned.get_or_init(|| {
            let nodes = self.sem.nodes();
            let mut out = HashSet::new();
            for n in nodes.iter() {
                let name = match n.kind() {
                    AstKind::StaticMemberExpression(m) => m.property.name.as_str(),
                    AstKind::ComputedMemberExpression(m) => match &m.expression {
                        Expression::StringLiteral(s) => s.value.as_str(),
                        // Positions of a list.
                        Expression::NumericLiteral(_)
                        | Expression::UpdateExpression(_)
                        | Expression::BinaryExpression(_) => continue,
                        _ => ANY,
                    },
                    AstKind::CallExpression(c) => {
                        let callee = self.slice(c.callee.span());
                        let new = matches!(
                            c.arguments.first().and_then(|a| a.as_expression()),
                            Some(Expression::ObjectExpression(_))
                        );
                        if WRITERS.contains(&callee) && !new {
                            out.insert(ANY);
                        }
                        continue;
                    }
                    _ => continue,
                };
                let span = n.kind().span();
                let written = match super::unwrap_parent(self, n.id()).1 {
                    AstKind::AssignmentExpression(a) => a.left.span().contains_inclusive(span),
                    AstKind::ForInStatement(s) => s.left.span().contains_inclusive(span),
                    AstKind::ForOfStatement(s) => s.left.span().contains_inclusive(span),
                    AstKind::UnaryExpression(u) => u.operator == UnaryOperator::Delete,
                    AstKind::UpdateExpression(_)
                    | AstKind::ArrayAssignmentTarget(_)
                    | AstKind::ObjectAssignmentTarget(_)
                    | AstKind::AssignmentTargetWithDefault(_)
                    | AstKind::AssignmentTargetPropertyProperty(_)
                    | AstKind::AssignmentTargetRest(_) => true,
                    _ => false,
                };
                if written {
                    out.insert(name);
                }
            }
            out
        })
    }
    pub fn mutated(&self, id: SymbolId) -> bool {
        let scope = self.sem.scoping();
        scope.symbol_is_mutated(id) || !scope.symbol_redeclarations(id).is_empty()
    }
    /// Code in this part of the file writes the name.
    pub fn written_in(&self, id: SymbolId, part: Span) -> bool {
        let nodes = self.sem.nodes();
        let mut uses = self.sem.scoping().get_resolved_references(id);
        uses.any(|r| r.is_write() && part.contains_inclusive(nodes.kind(r.node_id()).span()))
    }
    /// Code of another function than the declaring one uses the name.
    pub fn captured(&self, id: SymbolId) -> bool {
        let scope = self.sem.scoping();
        let nodes = self.sem.nodes();
        let around = |node: NodeId| {
            nodes
                .ancestors(node)
                .find(|n| {
                    matches!(
                        n.kind(),
                        AstKind::Function(_) | AstKind::ArrowFunctionExpression(_)
                    )
                })
                .map(|n| n.id())
        };
        let home = around(scope.symbol_declaration(id));
        scope
            .get_resolved_references(id)
            .any(|r| around(r.node_id()) != home)
    }
    /// Every write runs at most once per activation and in textual order, so
    /// the last value seen by the walk is the current one.
    pub fn settled(&self, id: SymbolId) -> bool {
        let scope = self.sem.scoping();
        let nodes = self.sem.nodes();
        let home = scope.symbol_scope_id(id);
        scope
            .get_resolved_references(id)
            .filter(|r| r.is_write())
            .all(|r| {
                for kind in nodes.ancestor_kinds(r.node_id()) {
                    match kind {
                        AstKind::ForStatement(_)
                        | AstKind::ForInStatement(_)
                        | AstKind::ForOfStatement(_)
                        | AstKind::WhileStatement(_)
                        | AstKind::DoWhileStatement(_)
                        | AstKind::SwitchStatement(_)
                        | AstKind::LabeledStatement(_)
                        | AstKind::TryStatement(_) => return false,
                        AstKind::Function(f) => {
                            return f.scope_id.get() == Some(home)
                                || f.body.as_ref().is_some_and(|b| {
                                    b.span.contains_inclusive(scope.symbol_span(id))
                                })
                        }
                        AstKind::ArrowFunctionExpression(f) => {
                            return f.span.contains_inclusive(scope.symbol_span(id))
                        }
                        _ => {}
                    }
                }
                false
            })
    }
    /// Declared outside of every function.
    pub fn is_module(&self, id: SymbolId) -> bool {
        let scope = self.sem.scoping();
        !scope
            .scope_ancestors(scope.symbol_scope_id(id))
            .any(|s| scope.scope_flags(s).is_function())
    }

    /// The nearest named function, method or variable around a node.
    pub fn owner(&self, node: NodeId) -> Option<(String, u32)> {
        let nodes = self.sem.nodes();
        let mut inner = false;
        for kind in nodes.ancestor_kinds(node) {
            match kind {
                AstKind::Function(f) => {
                    if let Some(id) = &f.id {
                        return Some((id.name.to_string(), id.span.start));
                    }
                    inner = true;
                }
                AstKind::ArrowFunctionExpression(_) => inner = true,
                AstKind::MethodDefinition(m) if inner => {
                    return Some((self.key(&m.key), m.key.span().start))
                }
                AstKind::PropertyDefinition(p) if inner => {
                    return Some((self.key(&p.key), p.key.span().start))
                }
                AstKind::ObjectProperty(p) if inner && p.method => {
                    return Some((self.key(&p.key), p.key.span().start))
                }
                AstKind::VariableDeclarator(v) if inner => {
                    if let (Some(id), Some(init)) = (v.id.get_binding_identifier(), &v.init) {
                        if init.get_inner_expression().is_function() {
                            return Some((id.name.to_string(), id.span.start));
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub fn key(&self, key: &PropertyKey<'a>) -> String {
        match key {
            PropertyKey::StringLiteral(s) => s.value.to_string(),
            _ => self.slice(key.span()).to_owned(),
        }
    }
}

/// Lazily parsed files of one query.
pub(crate) struct Units<'a, 'g, 'db> {
    pub graph: &'g Graph<'db>,
    pool: &'a Pool,
    used: usize,
    bytes: u64,
    loaded: HashMap<String, Option<Rc<Unit<'a>>>>,
    pub limited: bool,
}

impl<'a, 'g, 'db> Units<'a, 'g, 'db> {
    pub fn new(graph: &'g Graph<'db>, pool: &'a Pool) -> Self {
        Self {
            graph,
            pool,
            used: 0,
            bytes: 8 << 20,
            loaded: HashMap::new(),
            limited: false,
        }
    }

    /// Some file that was read may write a property with this name.
    pub fn rewritten(&self, name: &str) -> bool {
        self.assigned(name) || self.assigned(ANY)
    }

    /// Some file that was read writes a property with this name.
    pub fn assigned(&self, name: &str) -> bool {
        let mut units = self.loaded.values().flatten();
        units.any(|u| u.assigned().contains(name))
    }

    /// Every file that contributed to the analysis.
    pub fn paths(&self) -> Vec<String> {
        let mut out: Vec<_> = self
            .loaded
            .iter()
            .filter(|(_, unit)| unit.is_some())
            .map(|(path, _)| path.clone())
            .collect();
        out.sort();
        out
    }

    pub fn get(&mut self, path: &str) -> Result<Option<Rc<Unit<'a>>>> {
        if let Some(unit) = self.loaded.get(path) {
            return Ok(unit.clone());
        }
        if languages::for_path(self.graph.modules, path).is_none_or(|m| m.family() != "ecmascript")
        {
            return Ok(None);
        }
        let blob: Option<String> = self
            .graph
            .c
            .prepare_cached("SELECT blob FROM files WHERE root=? AND path=?")?
            .query_row([self.graph.root, path], |r| r.get(0))
            .optional()?;
        let Some(slot) = self.pool.0.get(self.used) else {
            self.limited = true;
            return Ok(None);
        };
        let unit = match blob
            .map(|b| context::read(Path::new(self.graph.root), path, &b, &mut self.bytes))
        {
            Some(Ok(text)) => {
                self.used += 1;
                let text = slot.1.get_or_init(|| text);
                Unit::parse(path, text, &slot.0).map(Rc::new)
            }
            Some(Err("read limit")) => {
                self.limited = true;
                None
            }
            _ => None,
        };
        self.loaded.insert(path.into(), unit.clone());
        Ok(unit)
    }
}
