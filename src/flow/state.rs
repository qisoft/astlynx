//! Every use of a declaration, and what the uses say about its stability.
//! State and mutation reports share this classification.
use super::{members::*, resolve::*, *};

const WINDOW: usize = 500;

#[derive(Clone)]
pub(crate) struct Use {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub access: &'static str,
    /// The surrounding expression.
    pub via: String,
    pub owner: String,
    /// Written by the constructor on the new object, before anyone can read.
    initial: bool,
}
impl Use {
    /// May change what a later read sees.
    pub fn writes(&self) -> bool {
        writes(self.access)
    }
    pub fn json(&self) -> Value {
        json!({"path":self.path,"line":self.line,"column":self.column,"access":self.access,
            "owner":self.owner,"via":self.via})
    }
}
pub(crate) fn writes(access: &str) -> bool {
    matches!(access, "write" | "read_write" | "delete" | "mutate")
}
/// The object leaves the file's sight. Somebody else may write it.
pub(crate) fn escapes(access: &str) -> bool {
    matches!(
        access,
        "argument" | "returned" | "alias" | "property" | "receiver_call"
    )
}

#[derive(Default)]
pub(crate) struct Uses {
    pub rows: Vec<Use>,
    /// Same spelling, but the receiver could not be resolved.
    pub unresolved: Vec<Use>,
    /// Same spelling, proven to mean something else.
    pub unrelated: usize,
    pub more: bool,
}

/// How the value at a node is used. `node` is an identifier reference or a
/// member expression.
///
/// `own` tells whether a method name belongs to project code of the object.
pub(crate) fn access(
    unit: &Unit,
    node: NodeId,
    own: &dyn Fn(&str) -> bool,
) -> (&'static str, Span) {
    let nodes = unit.sem.nodes();
    let mut node = node;
    let mut deep = false;
    let mut method = None;
    loop {
        let span = nodes.kind(node).span();
        let (parent, kind) = unwrap_parent(unit, node);
        let inside = |s: Span| s.contains_inclusive(span);
        let whole = kind.span();
        return (
            match kind {
                AstKind::StaticMemberExpression(m) if inside(m.object.span()) => {
                    method = Some(m.property.name.as_str());
                    deep = true;
                    node = parent;
                    continue;
                }
                AstKind::ComputedMemberExpression(m) if inside(m.object.span()) => {
                    method = None;
                    deep = true;
                    node = parent;
                    continue;
                }
                AstKind::PrivateFieldExpression(m) if inside(m.object.span()) => {
                    method = None;
                    deep = true;
                    node = parent;
                    continue;
                }
                // The value of these can be the object itself.
                AstKind::LogicalExpression(_) | AstKind::AwaitExpression(_) if !deep => {
                    node = parent;
                    continue;
                }
                AstKind::ConditionalExpression(c) if !deep && !inside(c.test.span()) => {
                    node = parent;
                    continue;
                }
                AstKind::SequenceExpression(s)
                    if !deep && s.expressions.last().is_some_and(|e| inside(e.span())) =>
                {
                    node = parent;
                    continue;
                }
                AstKind::AssignmentExpression(a) if inside(a.left.span()) => {
                    if a.operator.is_assign() {
                        "write"
                    } else {
                        "read_write"
                    }
                }
                AstKind::AssignmentExpression(_) if !deep => "alias",
                AstKind::UpdateExpression(_) => "read_write",
                AstKind::UnaryExpression(u) if u.operator == UnaryOperator::Delete => "delete",
                AstKind::AssignmentTargetWithDefault(a) if !deep && inside(a.init.span()) => {
                    "alias"
                }
                AstKind::AssignmentPattern(_) if !deep => "alias",
                AstKind::ArrayAssignmentTarget(_)
                | AstKind::ObjectAssignmentTarget(_)
                | AstKind::AssignmentTargetWithDefault(_)
                | AstKind::AssignmentTargetPropertyIdentifier(_)
                | AstKind::AssignmentTargetPropertyProperty(_)
                | AstKind::AssignmentTargetRest(_) => "write",
                AstKind::ForOfStatement(s) if inside(s.left.span()) => "write",
                AstKind::ForInStatement(s) if inside(s.left.span()) => "write",
                AstKind::CallExpression(c) if inside(c.callee.span()) => match method {
                    None if !deep => "call",
                    None => "receiver_call",
                    Some(name) if own(name) => "call",
                    Some(name) => match (builtin::anywhere(name), builtin::collection(name)) {
                        (builtin::Method::Array, _) | (_, builtin::Method::Collection) => "mutate",
                        (builtin::Method::Read, _) => "read",
                        _ if matches!(name, "get" | "has" | "at") => "read",
                        _ => "receiver_call",
                    },
                },
                AstKind::NewExpression(c) if inside(c.callee.span()) => "call",
                AstKind::CallExpression(c) if !deep => {
                    // Object.assign and its relatives write the first argument.
                    let first = c.arguments.first().is_some_and(|a| inside(a.span()));
                    let writes = |path: String| {
                        builtin::global(&path, 1) == Some("assign")
                            || builtin::writes_argument(&path)
                    };
                    match platform(unit, &c.callee)
                        .filter(|_| first)
                        .is_some_and(writes)
                    {
                        true => "mutate",
                        false => "argument",
                    }
                }
                AstKind::NewExpression(_) if !deep => "argument",
                AstKind::ReturnStatement(_)
                | AstKind::ThrowStatement(_)
                | AstKind::YieldExpression(_)
                    if !deep =>
                {
                    "returned"
                }
                AstKind::ExpressionStatement(_)
                    if !deep
                        && matches!(
                            nodes.parent_kind(nodes.parent_id(parent)),
                            AstKind::ArrowFunctionExpression(a) if a.expression
                        ) =>
                {
                    "returned"
                }
                AstKind::VariableDeclarator(_) if !deep => "alias",
                AstKind::ObjectProperty(_) | AstKind::PropertyDefinition(_) if !deep => "property",
                AstKind::ArrayExpression(_) if !deep => "property",
                AstKind::SpreadElement(_) => "read",
                AstKind::JSXExpressionContainer(_) if !deep => "property",
                AstKind::JSXOpeningElement(_) => "call",
                AstKind::ExportSpecifier(_) | AstKind::ExportDefaultDeclaration(_) => "export",
                AstKind::TSTypeReference(_)
                | AstKind::TSClassImplements(_)
                | AstKind::TSInterfaceHeritage(_)
                | AstKind::TSTypeQuery(_)
                | AstKind::TSQualifiedName(_) => "type",
                AstKind::Class(_) => "extends",
                _ => "read",
            },
            whole,
        );
    }
}

/// Path of a function of the platform, if no other code has taken its name.
fn platform(unit: &Unit, callee: &Expression) -> Option<String> {
    let mut root = callee.get_inner_expression();
    let mut path = vec![];
    while let Some(m) = root.as_member_expression() {
        path.push(m.static_property_name()?.to_owned());
        root = m.object().get_inner_expression();
    }
    let Expression::Identifier(id) = root else {
        return None;
    };
    let name = match unit.symbol(id) {
        None => Some(id.name.to_string()),
        Some(symbol) => {
            let (node, kind) = unit.declaration(symbol);
            let from = unit
                .sem
                .nodes()
                .ancestor_kinds(node)
                .find_map(|k| match k {
                    AstKind::ImportDeclaration(d) => Some(d.source.value.as_str()),
                    _ => None,
                })?;
            let crypto = from.strip_prefix("node:").unwrap_or(from) == "crypto";
            match kind {
                _ if !crypto => return None,
                AstKind::ImportSpecifier(s) => Some(format!("crypto.{}", s.imported.name())),
                AstKind::ImportDefaultSpecifier(_) | AstKind::ImportNamespaceSpecifier(_) => {
                    Some("crypto".into())
                }
                _ => None,
            }
        }
    }?;
    path.push(name);
    path.reverse();
    if path.len() > 1 && ["globalThis", "window", "self", "global"].contains(&path[0].as_str()) {
        path.remove(0);
    }
    Some(path.join("."))
}

impl<'a> Engine<'a, '_, '_> {
    fn use_at(&self, unit: &Rc<Unit<'a>>, node: NodeId, at: u32) -> Use {
        self.use_of(unit, node, at, &|_| false)
    }

    fn use_of(
        &self,
        unit: &Rc<Unit<'a>>,
        node: NodeId,
        at: u32,
        own: &dyn Fn(&str) -> bool,
    ) -> Use {
        let (access, span) = access(unit, node, own);
        let (line, column) = unit.pos(at);
        Use {
            path: unit.path.clone(),
            line,
            column,
            access,
            via: compact(unit.slice(span), 90),
            owner: unit
                .owner(node)
                .map_or_else(|| "<module>".into(), |(name, _)| name),
            initial: false,
        }
    }

    fn references(
        &self,
        unit: &Rc<Unit<'a>>,
        id: SymbolId,
        own: &dyn Fn(&str) -> bool,
        out: &mut Vec<Use>,
    ) {
        for r in unit.sem.scoping().get_resolved_references(id) {
            let at = unit.sem.nodes().kind(r.node_id()).span().start;
            out.push(self.use_of(unit, r.node_id(), at, own));
        }
    }

    /// Methods of an object that project code defines.
    fn methods(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        match self.symbol(unit, id)?.val {
            Val::Object(Kind::Literal(shape)) => {
                let methods = shape.entries().into_iter();
                out.extend(
                    methods
                        .filter(|(_, v)| matches!(v.val, Val::Func(_)))
                        .map(|(k, _)| k.to_string()),
                );
            }
            Val::Object(Kind::Instance(class, ..)) => {
                let mut at = Some(class);
                for _ in 0..8 {
                    let Some(class) = at.take() else { break };
                    for item in &class.class.body.body {
                        if let ClassElement::MethodDefinition(m) = item {
                            out.insert(class.unit.key(&m.key));
                        }
                    }
                    if let Some(Val::Class(next)) = self.superclass(&class).map(|v| v.val) {
                        at = Some(next);
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }

    /// Uses of a declared symbol in its own file and through imports.
    pub fn symbol_uses(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId) -> Result<Uses> {
        let mut uses = Uses::default();
        let methods = self.methods(unit, id)?;
        let own = |name: &str| methods.contains(name);
        self.references(unit, id, &own, &mut uses.rows);
        if !unit.is_module(id) {
            return Ok(uses);
        }
        // Barrels can publish the symbol under other names.
        let mut names = vec![unit.sem.scoping().symbol_name(id).to_owned()];
        let default = self.exported(&unit.path, "default", 0)?;
        if self.same(default, unit, id) {
            names.push("default".into());
        }
        let mut done = HashSet::new();
        let mut at = 0;
        while let Some(name) = names.get(at).cloned() {
            at += 1;
            if at > 16 {
                uses.more = true;
                break;
            }
            let rows = self
                .units
                .graph
                .rows("export_alias", &name, None, WINDOW + 1)?;
            uses.more |= rows.len() > WINDOW;
            for row in rows.iter().take(WINDOW) {
                let alias = strv(row, "detail").to_owned();
                if names.contains(&alias) {
                    continue;
                }
                let found = self.exported(strv(row, "path"), &alias, 0)?;
                if self.same(found, unit, id) {
                    names.push(alias);
                }
            }
            self.named_uses(unit, id, &name, &own, &mut done, &mut uses)?;
        }
        if names.iter().any(|n| n == "default") {
            let rows = self
                .units
                .graph
                .rows("default_import", "", None, WINDOW + 1)?;
            uses.more |= rows.len() > WINDOW;
            for row in rows.iter().take(WINDOW) {
                let path = strv(row, "path").to_owned();
                // Resolve the specifier first. It needs no parsing.
                let module = self
                    .units
                    .graph
                    .indexed_module(&path, strv(row, "detail"))?;
                if module.is_none() {
                    continue;
                }
                let Some(other) = self.units.get(&path)? else {
                    uses.more = true;
                    continue;
                };
                let local = other.sem.scoping().get_root_binding(strv(row, "name"));
                if let Some(local) = local.filter(|l| !done.contains(&(path.clone(), *l))) {
                    let found = self.imported(&other, local)?;
                    if self.same(found, unit, id) {
                        done.insert((path, local));
                        self.references(&other, local, &own, &mut uses.rows);
                    }
                }
            }
        }
        Ok(uses)
    }

    fn same(&self, found: Option<Found<'a>>, unit: &Unit<'a>, id: SymbolId) -> bool {
        matches!(found, Some(Found::Symbol(u, i)) if u.path == unit.path && i == id)
    }

    /// Imports and re-exports of a symbol under one published name.
    fn named_uses(
        &mut self,
        unit: &Rc<Unit<'a>>,
        id: SymbolId,
        name: &str,
        own: &dyn Fn(&str) -> bool,
        done: &mut HashSet<(String, SymbolId)>,
        uses: &mut Uses,
    ) -> Result<()> {
        let rows = self
            .units
            .graph
            .rows("references", name, None, WINDOW + 1)?;
        uses.more |= rows.len() > WINDOW;
        for row in rows.iter().take(WINDOW) {
            let path = strv(row, "path");
            if path == unit.path {
                continue;
            }
            let Some(other) = self.units.get(path)? else {
                uses.more = true;
                continue;
            };
            let Some((at, node)) = position(&other, row) else {
                continue;
            };
            match other.sem.nodes().kind(node) {
                AstKind::ImportSpecifier(s) => {
                    let Some(local) = s.local.symbol_id.get() else {
                        continue;
                    };
                    let found = self.imported(&other, local)?;
                    if !self.same(found, unit, id) {
                        uses.unrelated += 1;
                    } else if done.insert((path.to_owned(), local)) {
                        self.references(&other, local, own, &mut uses.rows);
                    }
                }
                AstKind::ExportSpecifier(s) => {
                    let found = self.exported(path, &s.exported.name(), 0)?;
                    if self.same(found, unit, id) {
                        let mut row = self.use_at(&other, node, at);
                        row.access = "export";
                        uses.rows.push(row);
                    }
                }
                AstKind::StaticMemberExpression(m) => {
                    if self.in_namespace(&other, &m.object, name, unit, id)? {
                        uses.rows.push(self.use_at(&other, node, at));
                    }
                }
                // const { save: local } = namespace
                AstKind::BindingProperty(p) if other.key(&p.key) == name => {
                    let whole = other.sem.nodes().parent_id(node);
                    let AstKind::VariableDeclarator(v) = other.sem.nodes().parent_kind(whole)
                    else {
                        continue;
                    };
                    let Some(init) = &v.init else { continue };
                    if !self.in_namespace(&other, init, name, unit, id)? {
                        continue;
                    }
                    uses.rows.push(self.use_at(&other, node, at));
                    let local = p.value.get_binding_identifier();
                    if let Some(local) = local.and_then(|id| id.symbol_id.get()) {
                        if done.insert((path.to_owned(), local)) {
                            self.references(&other, local, own, &mut uses.rows);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The expression is a namespace import, and its member is the symbol.
    fn in_namespace(
        &mut self,
        other: &Rc<Unit<'a>>,
        object: &Expression<'a>,
        name: &str,
        unit: &Unit<'a>,
        id: SymbolId,
    ) -> Result<bool> {
        let Expression::Identifier(object) = object.get_inner_expression() else {
            return Ok(false);
        };
        let Some(local) = other.symbol(object) else {
            return Ok(false);
        };
        let Some(Found::Namespace(module)) = self.imported(other, local)? else {
            return Ok(false);
        };
        let found = self.exported(&module, name, 0)?;
        Ok(self.same(found, unit, id))
    }

    fn related(&mut self, a: &Rc<ClassRef<'a>>, b: &Rc<ClassRef<'a>>) -> bool {
        let same = |x: &Rc<ClassRef>, y: &Rc<ClassRef>| {
            x.unit.path == y.unit.path && x.class.span == y.class.span
        };
        for (from, to) in [(a, b), (b, a)] {
            let mut at = from.clone();
            for _ in 0..8 {
                if same(&at, to) {
                    return true;
                }
                match self.superclass(&at).map(|v| v.val) {
                    Some(Val::Class(next)) => at = next,
                    _ => break,
                }
            }
        }
        false
    }

    /// Uses of a class member. The receiver decides whether a spelling counts.
    pub fn member_uses(
        &mut self,
        class: &Rc<ClassRef<'a>>,
        name: &str,
        fixed: bool,
    ) -> Result<Uses> {
        let mut uses = Uses::default();
        if let Some(private) = name.strip_prefix('#') {
            for node in class.unit.sem.nodes().iter() {
                if let AstKind::PrivateFieldExpression(p) = node.kind() {
                    if p.field.name == private && declares(&class.unit, node.id(), class, name) {
                        let mut row = self.use_at(&class.unit, node.id(), p.field.span.start);
                        row.initial = !fixed && initializes(&class.unit, node.id(), &p.object);
                        uses.rows.push(row);
                    }
                }
            }
            return Ok(uses);
        }
        let mut rows =
            self.units
                .graph
                .rows("references", name, Some((&class.unit.path, "")), WINDOW + 1)?;
        let others = self
            .units
            .graph
            .rows("references", name, None, WINDOW + 1)?;
        uses.more = others.len() > WINDOW;
        rows.extend(others.into_iter().filter(|r| r["path"] != class.unit.path));
        rows.truncate(WINDOW);
        for row in &rows {
            let Some(unit) = self.units.get(strv(row, "path"))? else {
                uses.more = true;
                continue;
            };
            let Some((at, node)) = position(&unit, row) else {
                continue;
            };
            let nodes = unit.sem.nodes();
            let (object, node) = match nodes.kind(node) {
                AstKind::StaticMemberExpression(m) => (&m.object, node),
                // const { field } = object
                AstKind::BindingProperty(p) => {
                    let init = nodes.ancestor_kinds(node).find_map(|k| match k {
                        AstKind::VariableDeclarator(v) => v.init.as_ref(),
                        _ => None,
                    });
                    match init {
                        Some(init) if unit.key(&p.key) == name => (init, node),
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let mut row = self.use_at(&unit, node, at);
            row.initial = !fixed && initializes(&unit, node, object);
            let this = self
                .lexical_class(&unit, object.span())
                .map(|(class, fixed)| match fixed {
                    true => class_value(&class),
                    false => {
                        let kind = Kind::Instance(class, true, None);
                        Arg::object(kind, "this".into(), Home::Receiver)
                    }
                });
            let value = match (object.get_inner_expression(), this) {
                (Expression::ThisExpression(_), Some(this)) => this,
                (inner, this) => {
                    let frame = self.outside(&unit, false, this);
                    self.quietly(|e| e.expr(&frame, inner, &Cx::default()))?
                }
            };
            let kind = match value.val {
                Val::Class(other) => {
                    // The class itself has the static members only.
                    if fixed && self.related(class, &other) {
                        uses.rows.push(row);
                    } else {
                        uses.unrelated += 1;
                    }
                    continue;
                }
                Val::Object(Kind::Instance(..) | Kind::Interface(..)) if fixed => {
                    uses.unrelated += 1;
                    continue;
                }
                Val::Object(kind) => Some(kind),
                _ => None,
            };
            match kind {
                Some(Kind::Instance(other, ..)) => {
                    if self.related(class, &other) {
                        uses.rows.push(row);
                    } else {
                        uses.unrelated += 1;
                    }
                }
                Some(Kind::Interface(u, ty)) => {
                    let (found, more) = self.descendants(&u, &ty)?;
                    if found.iter().any(|c| self.related(class, c)) {
                        row.via = compact(&format!("{} (as {ty})", row.via), 100);
                        uses.rows.push(row);
                    } else if more {
                        uses.unresolved.push(row);
                    } else {
                        uses.unrelated += 1;
                    }
                }
                Some(Kind::Unknown | Kind::Promise(..) | Kind::Either(_)) | None => {
                    uses.unresolved.push(row)
                }
                Some(_) => uses.unrelated += 1,
            }
        }
        Ok(uses)
    }

    /// Uses of an object member such as `db.insert`, defined in the literal or
    /// assigned later.
    pub fn property_uses(&mut self, def: &Rc<Def<'a>>) -> Result<Option<Uses>> {
        let unit = &def.unit;
        let nodes = unit.sem.nodes();
        let holder = nodes.iter().find_map(|n| match n.kind() {
            AstKind::ObjectProperty(p) if p.key.span().start == def.at => Some((n.id(), None)),
            AstKind::StaticMemberExpression(m)
                if m.property.span.start == def.at
                    && matches!(nodes.parent_kind(n.id()), AstKind::AssignmentExpression(_)) =>
            {
                Some((n.id(), Some(m.object.get_inner_expression())))
            }
            _ => None,
        });
        let Some((node, object)) = holder else {
            return Ok(None);
        };
        let id = match object {
            None => match unwrap_parent(unit, nodes.parent_id(node)).1 {
                AstKind::VariableDeclarator(v) => {
                    v.id.get_binding_identifier()
                        .and_then(|id| id.symbol_id.get())
                }
                _ => return Ok(None),
            },
            Some(Expression::Identifier(id)) => unit.symbol(id),
            Some(_) => None,
        };
        let Some(id) = id else {
            // Uses through an object that has no name here stay unknown.
            return Ok(object.map(|_| Uses {
                more: true,
                ..Uses::default()
            }));
        };
        let holder = self.symbol_uses(unit, id)?;
        let mut uses = Uses {
            more: holder.more,
            ..Uses::default()
        };
        for row in holder.rows {
            let Some(other) = self.units.get(&row.path)? else {
                continue;
            };
            let at = other.offset(row.line, row.column).unwrap_or(0);
            let Some(&node) = other.names().get(&at) else {
                continue;
            };
            let (parent, kind) = unwrap_parent(&other, node);
            match kind {
                AstKind::StaticMemberExpression(m) => {
                    if m.property.name == def.name {
                        uses.rows
                            .push(self.use_at(&other, parent, m.property.span.start));
                    }
                }
                AstKind::ComputedMemberExpression(m) => {
                    if !matches!(&m.expression, Expression::StringLiteral(s) if s.value != def.name)
                    {
                        let mut use_ = self.use_at(&other, parent, m.span.start);
                        use_.via = compact(&format!("{} (computed key)", use_.via), 100);
                        uses.rows.push(use_);
                    }
                }
                AstKind::ObjectProperty(_)
                | AstKind::CallExpression(_)
                | AstKind::VariableDeclarator(_)
                | AstKind::ReturnStatement(_) => uses.unresolved.push(row),
                _ => {}
            }
        }
        Ok(Some(uses))
    }

    pub fn item_uses(&mut self, item: &Item<'a>) -> Result<Uses> {
        match item {
            Item::Symbol(unit, id) | Item::Made(unit, id, _) => self.symbol_uses(unit, *id),
            Item::Class(c) => match c.class.id.as_ref().and_then(|id| id.symbol_id.get()) {
                Some(id) => self.symbol_uses(&c.unit.clone(), id),
                None => Ok(Uses::default()),
            },
            Item::Field(class, name, fixed) => self.member_uses(class, name, *fixed),
            Item::Callable(def) => {
                if let Some(class) = &def.class {
                    let fixed = fixed(class, def.at);
                    return self.member_uses(class, &def.name, fixed);
                }
                if let Some(uses) = self.property_uses(def)? {
                    return Ok(uses);
                }
                let node = def.unit.names().get(&def.at).copied();
                let id = node.and_then(|n| match def.unit.sem.nodes().kind(n) {
                    AstKind::BindingIdentifier(id) => id.symbol_id.get(),
                    _ => None,
                });
                match id {
                    Some(id) => self.symbol_uses(&def.unit.clone(), id),
                    None => Ok(Uses::default()),
                }
            }
        }
    }

    /// Can a later read see another value? Lists the evidence either way.
    pub fn stability(&mut self, input: &Input<'a>) -> Result<Value> {
        // Another name of the same object exists.
        let mut borrowed = false;
        // A plain value stays the same wherever it goes.
        let mut plain = false;
        let (uses, declared, fixed) = match &input.source {
            Source::Environment => {
                return Ok(json!({"stable":"no","reason":"environment"}));
            }
            Source::Symbol(unit, id) => {
                let uses = self.symbol_uses(unit, *id)?;
                let span = unit.sem.scoping().symbol_span(*id);
                let fixed = match unit.declaration(*id).1 {
                    AstKind::VariableDeclarator(v) => {
                        let value = v.init.as_ref().map(Expression::get_inner_expression);
                        plain = types::plain(v.id.type_annotation.as_deref())
                            || value.is_some_and(|e| plain_value(unit, e));
                        borrowed = !plain && value.is_some_and(|e| !own_object(unit, e));
                        v.kind.is_const()
                            && v.init.as_ref().is_some_and(|e| {
                                let frozen = freezes(unit, e);
                                let closed = frozen || !borrowed && sealed(unit, *id);
                                e.get_inner_expression().is_literal()
                                    || self
                                        .symbol(unit, *id)
                                        .is_ok_and(|v| fixed_value(&v, closed))
                            })
                    }
                    _ => false,
                };
                (uses, (unit.clone(), span), fixed)
            }
            Source::Member(class, name, of_class) => {
                let uses = self.member_uses(class, name, *of_class)?;
                let (span, fixed) = match own_member(class, name, *of_class, false) {
                    Some(Member::Property(_, p)) => {
                        plain = types::plain(p.type_annotation.as_deref());
                        (
                            p.key.span(),
                            p.readonly && p.value.as_ref().is_some_and(|v| v.is_literal()),
                        )
                    }
                    Some(Member::Param(_, p)) => {
                        plain = types::plain(p.pattern.type_annotation.as_deref());
                        (p.span, false)
                    }
                    _ => (class.class.span, false),
                };
                (uses, (class.unit.clone(), span), fixed)
            }
        };
        let (line, _) = declared.0.pos(declared.1.start);
        let mut out = json!({"declared":{"path":declared.0.path,"line":line}});
        let writers: Vec<_> = uses
            .rows
            .iter()
            .filter(|u| u.writes() && !u.initial)
            .collect();
        if fixed && writers.is_empty() {
            out["stable"] = json!("yes");
            return Ok(out);
        }
        let leaks: Vec<_> = uses
            .rows
            .iter()
            .chain(&uses.unresolved)
            .filter(|u| {
                escapes(u.access) && !plain
                    || uses.unresolved.iter().any(|x| x.at() == u.at()) && u.writes()
            })
            .collect();
        if !writers.is_empty() {
            out["stable"] = json!("no");
            out["reason"] = json!("written elsewhere");
            out["writers"] = json!(writers.iter().map(|w| w.json()).collect::<Vec<_>>());
        } else if uses.more || borrowed || !leaks.is_empty() {
            out["stable"] = json!("unknown");
            out["reason"] = json!(match uses.more {
                true => "not every reference was checked",
                false if borrowed => "other code may hold the same object",
                false => "the object is handed to other code",
            });
            out["escapes"] = json!(leaks.iter().map(|w| w.json()).collect::<Vec<_>>());
        } else {
            out["stable"] = json!("no writer found");
        }
        Ok(out)
    }
}

/// The initializer is no object.
fn plain_value(unit: &Unit, e: &Expression) -> bool {
    match e {
        Expression::TemplateLiteral(_)
        | Expression::BinaryExpression(_)
        | Expression::UnaryExpression(_) => true,
        Expression::CallExpression(c) => platform(unit, &c.callee).is_some_and(|path| {
            matches!(
                path.as_str(),
                "Symbol" | "Symbol.for" | "String" | "Number" | "Boolean"
            )
        }),
        _ => e.is_literal() && !matches!(e, Expression::RegExpLiteral(_)),
    }
}

fn freezes(unit: &Unit, e: &Expression) -> bool {
    matches!(e.get_inner_expression(), Expression::CallExpression(c)
        if platform(unit, &c.callee).is_some_and(|path| path == "Object.freeze"))
}

/// The initializer makes a value of its own. A name, a property or a call can
/// lead to an object that other code holds as well.
fn own_object(unit: &Unit, e: &Expression) -> bool {
    let own = |e: &Expression| own_object(unit, e);
    match e.get_inner_expression() {
        Expression::Identifier(id) => id.name == "undefined",
        Expression::ConditionalExpression(c) => own(&c.consequent) && own(&c.alternate),
        Expression::LogicalExpression(l) => own(&l.left) && own(&l.right),
        Expression::SequenceExpression(s) => s.expressions.last().is_none_or(own),
        // A proxy stands for its target.
        Expression::NewExpression(n) => {
            platform(unit, &n.callee).is_none_or(|path| path != "Proxy" && path != "Object")
        }
        Expression::CallExpression(c) => {
            let Some(path) = platform(unit, &c.callee) else {
                // `'a b'.split(' ')` makes a list. Another object can have its
                // own method with that name.
                let member = c.callee.get_inner_expression().as_member_expression();
                return member.is_some_and(|m| {
                    let known = matches!(
                        m.object().get_inner_expression(),
                        Expression::StringLiteral(_)
                            | Expression::TemplateLiteral(_)
                            | Expression::ArrayExpression(_)
                    );
                    let name = m.static_property_name().unwrap_or_default();
                    known && builtin::result(name) == builtin::Shape::Array
                });
            };
            let same = builtin::locks(&path) || builtin::global(&path, 1) == Some("assign");
            match c.arguments.first().and_then(|a| a.as_expression()) {
                // They return the object that they get.
                Some(first) if same => own(first),
                _ => builtin::global(&path, 1).is_some() && !builtin::hands_back(&path),
            }
        }
        Expression::StaticMemberExpression(_)
        | Expression::ComputedMemberExpression(_)
        | Expression::PrivateFieldExpression(_)
        | Expression::ChainExpression(_)
        | Expression::AssignmentExpression(_)
        | Expression::AwaitExpression(_)
        | Expression::YieldExpression(_)
        | Expression::TaggedTemplateExpression(_)
        | Expression::ImportExpression(_)
        | Expression::ThisExpression(_) => false,
        _ => true,
    }
}

/// Every use only looks a property up or tests for one, and no other file can
/// name the object. So nobody else ever holds it.
fn sealed(unit: &Unit, id: SymbolId) -> bool {
    let nodes = unit.sem.nodes();
    let exported = nodes.ancestor_kinds(unit.declaration(id).0).any(|k| {
        matches!(
            k,
            AstKind::ExportNamedDeclaration(_) | AstKind::ExportDefaultDeclaration(_)
        )
    });
    let looks_up = |node: NodeId| {
        let span = nodes.kind(node).span();
        let (parent, kind) = unwrap_parent(unit, node);
        match kind {
            AstKind::BinaryExpression(b) => {
                b.operator == BinaryOperator::In && b.right.span().contains_inclusive(span)
            }
            AstKind::StaticMemberExpression(_) | AstKind::ComputedMemberExpression(_) => {
                let method = matches!(kind, AstKind::StaticMemberExpression(m)
                    if ["includes", "indexOf", "hasOwnProperty", "join"].contains(&m.property.name.as_str()));
                let object = match kind {
                    AstKind::StaticMemberExpression(m) => m.object.span(),
                    AstKind::ComputedMemberExpression(m) => m.object.span(),
                    _ => return false,
                };
                let called = matches!(unwrap_parent(unit, parent).1, AstKind::CallExpression(c)
                    if c.callee.span().contains_inclusive(kind.span()));
                object.contains_inclusive(span)
                    && (method || !called)
                    && access(unit, node, &|_| false).0 == "read"
            }
            _ => false,
        }
    };
    let mut uses = unit.sem.scoping().get_resolved_references(id);
    !exported && uses.all(|r| r.is_type() || looks_up(r.node_id()))
}

/// Nothing can change this value. Freezing protects one level only.
fn fixed_value(value: &Arg, frozen: bool) -> bool {
    let plain = |v: &Val| {
        matches!(
            v,
            Val::Num(_) | Val::Str(_) | Val::Bool(_) | Val::Null | Val::Undefined
        )
    };
    match &value.val {
        Val::Object(Kind::Literal(shape) | Kind::Array(shape)) if frozen => {
            !shape.is_open()
                && shape.any_getter().is_empty()
                && shape.entries().iter().all(|(_, p)| plain(&p.val))
        }
        v => plain(v),
    }
}

/// The private name at this node is the one of the class. An inner class can have
/// its own under the same name.
fn declares<'a>(unit: &Unit<'a>, node: NodeId, class: &ClassRef, name: &str) -> bool {
    let around = unit.sem.nodes().ancestor_kinds(node);
    let mut around = around.filter_map(|kind| match kind {
        AstKind::Class(c) => Some(c),
        _ => None,
    });
    let own = |c: &'a Class<'a>| {
        let mut items = c.body.body.iter();
        items.any(|i| i.property_key().is_some_and(|key| unit.key(key) == name))
    };
    let owner = around.find(|c| own(c));
    owner.is_some_and(|c| c.span == class.class.span)
}

/// The code of a constructor itself uses its own object. A function inside
/// can run later.
fn initializes(unit: &Unit, node: NodeId, object: &Expression) -> bool {
    let nodes = unit.sem.nodes();
    let function = nodes.ancestors(node).find(|n| {
        matches!(
            n.kind(),
            AstKind::Function(_) | AstKind::ArrowFunctionExpression(_)
        )
    });
    let method = function.map(|f| nodes.parent_kind(f.id()));
    matches!(object.get_inner_expression(), Expression::ThisExpression(_))
        && matches!(method, Some(AstKind::MethodDefinition(m))
            if m.kind == MethodDefinitionKind::Constructor)
}

impl Use {
    fn at(&self) -> (&str, usize, usize) {
        (&self.path, self.line, self.column)
    }
}

fn position<'a>(unit: &Unit<'a>, row: &Value) -> Option<(u32, NodeId)> {
    let at = unit.offset(
        row["line"].as_u64()? as usize,
        row["column"].as_u64()? as usize,
    )?;
    Some((at, *unit.names().get(&at)?))
}
