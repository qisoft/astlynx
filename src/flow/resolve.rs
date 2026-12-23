//! Binds names and imports to the declarations behind them.
use super::{members::*, *};

const MAX_HOPS: usize = 12;

#[derive(Clone)]
pub(super) enum Found<'a> {
    Symbol(Rc<Unit<'a>>, SymbolId),
    Value(Rc<Unit<'a>>, &'a Expression<'a>),
    /// A default export without a name.
    Nameless(Rc<Unit<'a>>, &'a ExportDefaultDeclarationKind<'a>),
    Namespace(String),
    External(String, String),
}

/// What a declaration position refers to.
pub(crate) enum Item<'a> {
    Callable(Rc<Def<'a>>),
    /// A variable that holds a function made by other code.
    Made(Rc<Unit<'a>>, SymbolId, Rc<Closure<'a>>),
    Class(Rc<ClassRef<'a>>),
    /// The flag marks a static field.
    Field(Rc<ClassRef<'a>>, String, bool),
    Symbol(Rc<Unit<'a>>, SymbolId),
}

pub(super) fn callable<'a>(e: &'a Expression<'a>) -> Option<Callable<'a>> {
    match e.get_inner_expression() {
        Expression::FunctionExpression(f) => Some(Callable::Function(f)),
        Expression::ArrowFunctionExpression(f) => Some(Callable::Arrow(f)),
        _ => None,
    }
}

impl<'a> Engine<'a, '_, '_> {
    /// Find the declaration whose name starts at a graph position.
    pub fn item(&mut self, path: &str, line: usize, column: usize) -> Result<Option<Item<'a>>> {
        let Some(unit) = self.units.get(path)? else {
            return Ok(None);
        };
        let Some(at) = unit.offset(line, column) else {
            return Ok(None);
        };
        for node in unit.sem.nodes().iter() {
            let kind = node.kind();
            if !kind.span().contains_inclusive(Span::empty(at)) {
                continue;
            }
            match kind {
                AstKind::Function(f) => {
                    if let Some(id) = f.id.as_ref().filter(|id| id.span.start == at) {
                        let Some(symbol) = id.symbol_id.get() else {
                            continue;
                        };
                        if f.body.is_none() {
                            // An overload stands for its implementation.
                            if let Val::Func(c) = self.symbol(&unit, symbol)?.val {
                                return Ok(Some(Item::Callable(c.def.clone())));
                            }
                        }
                        return Ok(Some(Item::Callable(Rc::new(Def {
                            unit: unit.clone(),
                            name: id.name.to_string(),
                            at,
                            span: f.span,
                            call: Callable::Function(f),
                            class: None,
                        }))));
                    }
                }
                AstKind::Class(c) => {
                    if c.id.as_ref().is_some_and(|id| id.span.start == at) {
                        return Ok(Some(Item::Class(self.class_ref(&unit, c))));
                    }
                    for item in &c.body.body {
                        let class = || self.class_ref(&unit, c);
                        match item {
                            ClassElement::MethodDefinition(m) if m.key.span().start == at => {
                                let class = class();
                                let name = unit.key(&m.key);
                                let mut chosen = &**m;
                                if m.value.body.is_none() {
                                    chosen = c
                                        .body
                                        .body
                                        .iter()
                                        .filter_map(|i| match i {
                                            ClassElement::MethodDefinition(o)
                                                if o.value.body.is_some()
                                                    && (o.kind, o.r#static)
                                                        == (m.kind, m.r#static)
                                                    && unit.key(&o.key) == name =>
                                            {
                                                Some(&**o)
                                            }
                                            _ => None,
                                        })
                                        .next()
                                        .unwrap_or(m);
                                }
                                return Ok(Some(Item::Callable(method(&class, chosen))));
                            }
                            ClassElement::PropertyDefinition(p) if p.key.span().start == at => {
                                let class = class();
                                return Ok(Some(match p.value.as_ref().and_then(callable) {
                                    Some(call) => Item::Callable(Rc::new(Def {
                                        unit: unit.clone(),
                                        name: unit.key(&p.key),
                                        at,
                                        span: p.span,
                                        call,
                                        class: Some(class),
                                    })),
                                    None => Item::Field(class, unit.key(&p.key), p.r#static),
                                }));
                            }
                            _ => {}
                        }
                    }
                }
                AstKind::FormalParameter(p) if p.accessibility.is_some() || p.readonly => {
                    if let Some(id) = p
                        .pattern
                        .get_binding_identifier()
                        .filter(|id| id.span.start == at)
                    {
                        let class =
                            unit.sem
                                .nodes()
                                .ancestor_kinds(node.id())
                                .find_map(|k| match k {
                                    AstKind::Class(c) => Some(c),
                                    _ => None,
                                });
                        if let Some(c) = class {
                            return Ok(Some(Item::Field(
                                self.class_ref(&unit, c),
                                id.name.to_string(),
                                false,
                            )));
                        }
                    }
                }
                AstKind::ObjectProperty(p) if p.key.span().start == at => {
                    if let Some(call) = callable(&p.value) {
                        return Ok(Some(Item::Callable(Rc::new(Def {
                            unit: unit.clone(),
                            name: unit.key(&p.key),
                            at,
                            span: p.span,
                            call,
                            class: None,
                        }))));
                    }
                }
                // target.name = function () {}
                AstKind::AssignmentExpression(a) => {
                    let name = match a.left.as_member_expression() {
                        Some(MemberExpression::StaticMemberExpression(m)) => &m.property,
                        _ => continue,
                    };
                    if name.span.start == at {
                        if let Some(call) = callable(&a.right) {
                            return Ok(Some(Item::Callable(Rc::new(Def {
                                unit: unit.clone(),
                                name: name.name.to_string(),
                                at,
                                span: a.span,
                                call,
                                class: None,
                            }))));
                        }
                    }
                }
                AstKind::VariableDeclarator(v) => {
                    let Some(id) =
                        v.id.get_binding_identifier()
                            .filter(|id| id.span.start == at)
                    else {
                        continue;
                    };
                    if let Some(call) = v.init.as_ref().and_then(callable) {
                        return Ok(Some(Item::Callable(Rc::new(Def {
                            unit: unit.clone(),
                            name: id.name.to_string(),
                            at,
                            span: v.span,
                            call,
                            class: None,
                        }))));
                    }
                    let Some(symbol) = id.symbol_id.get() else {
                        continue;
                    };
                    // A wrapper or a factory may still produce a known function.
                    if matches!(
                        v.init.as_ref().map(|e| e.get_inner_expression()),
                        Some(Expression::CallExpression(_))
                    ) {
                        let value = self.symbol(&unit, symbol)?;
                        if let Val::Func(c) = value.val {
                            return Ok(Some(Item::Made(unit.clone(), symbol, c)));
                        }
                    }
                    return Ok(Some(Item::Symbol(unit.clone(), symbol)));
                }
                AstKind::BindingIdentifier(id) if id.span.start == at => {
                    if let Some(symbol) = id.symbol_id.get() {
                        if !matches!(
                            unit.declaration(symbol).1,
                            AstKind::Function(_)
                                | AstKind::Class(_)
                                | AstKind::VariableDeclarator(_)
                                | AstKind::FormalParameter(_)
                        ) {
                            return Ok(Some(Item::Symbol(unit.clone(), symbol)));
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    pub(super) fn class_ref(&self, unit: &Rc<Unit<'a>>, class: &'a Class<'a>) -> Rc<ClassRef<'a>> {
        Rc::new(ClassRef {
            unit: unit.clone(),
            name: class
                .id
                .as_ref()
                .map_or_else(String::new, |i| i.name.to_string()),
            class,
            scope: None,
        })
    }

    /// A frame for code outside of the walked activations.
    pub(super) fn outside(
        &mut self,
        unit: &Rc<Unit<'a>>,
        module: bool,
        this: Option<Arg<'a>>,
    ) -> Rc<Frame<'a>> {
        self.frame(0, unit, None, this, module)
    }

    /// Value of a binding that no active frame holds.
    pub(super) fn symbol(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId) -> Result<Arg<'a>> {
        let key = (unit.path.clone(), id);
        if let Some(arg) = self.globals.get(&key) {
            return Ok(arg.clone());
        }
        let name = unit.sem.scoping().symbol_name(id).to_owned();
        let module = unit.is_module(id);
        let (home, label) = if module {
            (Home::Module, format!("{}::{name}", unit.path))
        } else {
            (Home::Captured, name.clone())
        };
        let blank = Arg::stored(label.clone(), home);
        let label = blank.id.clone();
        // Breaks cycles between initializers.
        self.globals.insert(key.clone(), blank.clone());
        let (_, kind) = unit.declaration(id);
        let mut value = match kind {
            AstKind::Function(f) => {
                let mut f = f;
                if f.body.is_none() {
                    for r in unit.sem.scoping().symbol_redeclarations(id) {
                        if let AstKind::Function(other) = unit.sem.nodes().kind(r.declaration) {
                            if other.body.is_some() {
                                f = other;
                            }
                        }
                    }
                }
                let at = f.id.as_ref().map_or(f.span.start, |i| i.span.start);
                let def = Def {
                    unit: unit.clone(),
                    name,
                    at,
                    span: f.span,
                    call: Callable::Function(f),
                    class: None,
                };
                closure_of(Rc::new(def), None)
            }
            AstKind::Class(c) => Arg {
                home,
                ..class_value(&self.class_ref(unit, c))
            },
            AstKind::ImportSpecifier(_)
            | AstKind::ImportDefaultSpecifier(_)
            | AstKind::ImportNamespaceSpecifier(_) => match self.imported(unit, id)? {
                Some(found) => self.found(found)?,
                None => blank,
            },
            AstKind::TSEnumDeclaration(_) => Arg::object(Kind::Builtin, label.clone(), Home::Local),
            AstKind::VariableDeclarator(v) => {
                let mut value = match (&v.id.kind, &v.init) {
                    (BindingPatternKind::BindingIdentifier(_), Some(init)) => {
                        self.initializer(unit, init, module, None)?
                    }
                    // Destructured imports of CommonJS modules.
                    (BindingPatternKind::ObjectPattern(p), Some(init)) => {
                        let source = self.initializer(unit, init, module, None)?;
                        let key = p.properties.iter().find_map(|p| {
                            let id = p.value.get_binding_identifier()?;
                            (id.name == name).then(|| unit.key(&p.key))
                        });
                        match key {
                            Some(key) => self.member(&source, &key),
                            None => blank.clone(),
                        }
                    }
                    _ => blank.clone(),
                };
                let declared = v.id.type_annotation.as_ref();
                if matches!(value.val, Val::Unknown) {
                    if let Some(t) = declared {
                        let kind = self.type_kind(unit, &t.type_annotation);
                        if !matches!(kind, Kind::Unknown) {
                            value.val = Val::Object(kind);
                        }
                    }
                }
                // A record annotation hides nothing, but other keys may appear.
                if unit.mutated(id) {
                    value.exact = false;
                    if matches!(value.val, Val::Func(_) | Val::Any(_)) {
                        // The first one runs until another takes its place.
                        value = value.join(Arg::stored(label.clone(), home));
                    } else if !matches!(value.val, Val::Object(_)) {
                        value.val = Val::Unknown;
                    }
                }
                // Evaluated once. The value does not differ between calls.
                value.fresh.clear();
                // An object created by the initializer belongs to the binding.
                let own = value.id.is_empty()
                    || value.home == Home::Local
                    || value
                        .id
                        .strip_prefix(&format!("{}:", unit.path))
                        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
                if own {
                    value.id = label.clone();
                    value.home = home;
                    self.settle_parts(&value, 0);
                }
                value
            }
            _ => {
                let annotation = match kind {
                    AstKind::FormalParameter(p) => p.pattern.type_annotation.as_ref(),
                    _ => None,
                };
                let mut value = blank;
                if let Some(t) = annotation {
                    let kind = self.type_kind(unit, &t.type_annotation);
                    if !matches!(kind, Kind::Unknown) {
                        value.val = Val::Object(kind);
                    }
                }
                value
            }
        };
        if unit.mutated(id) && !matches!(value.val, Val::Func(_) | Val::Class(_)) {
            value.fresh.insert(format!("state {label}"));
        }
        if unit.sem.scoping().symbol_is_mutated(id) && matches!(value.val, Val::Func(_)) {
            // Another function may have replaced the declared one.
            value = value.join(Arg::stored(label, home));
        }
        self.globals.insert(key, value.clone());
        Ok(value)
    }

    /// The object that a method of a literal belongs to, for a walk that starts
    /// with the method.
    pub(super) fn literal_of(&mut self, def: &Def<'a>) -> Result<Option<Arg<'a>>> {
        let unit = def.unit.clone();
        let nodes = unit.sem.nodes();
        let mut all = nodes.iter();
        let method = all.find(
            |n| matches!(n.kind(), AstKind::ObjectProperty(p) if p.key.span().start == def.at),
        );
        let Some(method) = method.filter(|_| def.class.is_none() && !def.call.arrow()) else {
            return Ok(None);
        };
        let around = nodes.parent_id(method.id());
        let span = nodes.kind(around).span();
        let (_, holder) = unwrap_parent(&unit, around);
        let value = match holder {
            AstKind::VariableDeclarator(v) => {
                let id = v.id.get_binding_identifier();
                let id = id.and_then(|id| id.symbol_id.get());
                if let Some(id) = id.filter(|id| unit.is_module(*id)) {
                    return self.symbol(&unit, id).map(Some);
                }
                v.init.as_ref()
            }
            AstKind::ObjectProperty(p) => Some(&p.value),
            AstKind::AssignmentExpression(a) => Some(&a.right),
            AstKind::ReturnStatement(r) => r.argument.as_ref(),
            AstKind::ExportDefaultDeclaration(d) => d.declaration.as_expression(),
            _ => None,
        };
        let value = value.filter(|v| v.get_inner_expression().span() == span);
        let Some(value) = value else { return Ok(None) };
        let mut this = self.initializer(&unit, value, false, None)?;
        (this.id, this.home) = ("this".into(), Home::Receiver);
        self.settle_parts(&this, 0);
        Ok(Some(this))
    }

    pub(super) fn initializer(
        &mut self,
        unit: &Rc<Unit<'a>>,
        init: &'a Expression<'a>,
        module: bool,
        this: Option<Arg<'a>>,
    ) -> Result<Arg<'a>> {
        if self.silent > 4 {
            return Ok(Arg::unknown());
        }
        let frame = self.outside(unit, module, this);
        self.quietly(|e| e.expr(&frame, init, &Cx::default()))
    }

    pub(super) fn found(&mut self, found: Found<'a>) -> Result<Arg<'a>> {
        Ok(match found {
            Found::Symbol(unit, id) => self.symbol(&unit, id)?,
            Found::Value(unit, e) => self.initializer(&unit, e, true, None)?,
            Found::Nameless(unit, kind) => match kind {
                ExportDefaultDeclarationKind::FunctionDeclaration(func) => {
                    let frame = self.outside(&unit, true, None);
                    let (at, name) = (func.span.start, "default".to_owned());
                    self.closure(&frame, Callable::Function(func), name, at, func.span)
                }
                ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                    members::class_value(&self.class_ref(&unit, class))
                }
                _ => Arg::unknown(),
            },
            Found::Namespace(path) => {
                Arg::object(Kind::Namespace(path.clone()), path, Home::Module)
            }
            Found::External(module, name) => {
                let id = format!("{module}:{name}");
                Arg::object(Kind::External(module, name), id, Home::Module)
            }
        })
    }

    /// Declaration behind an import binding of this file.
    pub(super) fn imported(
        &mut self,
        unit: &Rc<Unit<'a>>,
        id: SymbolId,
    ) -> Result<Option<Found<'a>>> {
        self.imported_at(unit, id, 0)
    }

    fn imported_at(
        &mut self,
        unit: &Rc<Unit<'a>>,
        id: SymbolId,
        hops: usize,
    ) -> Result<Option<Found<'a>>> {
        let (node, kind) = unit.declaration(id);
        let name = match kind {
            AstKind::ImportSpecifier(s) => s.imported.name().to_string(),
            AstKind::ImportDefaultSpecifier(_) => "default".into(),
            AstKind::ImportNamespaceSpecifier(_) => "*".into(),
            _ => return Ok(None),
        };
        let Some(source) = unit.sem.nodes().ancestor_kinds(node).find_map(|k| match k {
            AstKind::ImportDeclaration(d) => Some(d.source.value.to_string()),
            _ => None,
        }) else {
            return Ok(None);
        };
        self.module_export(&unit.path.clone(), &source, &name, hops)
    }

    pub(super) fn module_export(
        &mut self,
        importer: &str,
        source: &str,
        name: &str,
        hops: usize,
    ) -> Result<Option<Found<'a>>> {
        match self.units.graph.indexed_module(importer, source)? {
            Some(path) if name == "*" => Ok(Some(Found::Namespace(path))),
            Some(path) => self.exported(&path, name, hops + 1),
            None if source.starts_with('.') => Ok(None),
            None => Ok(Some(Found::External(source.into(), name.into()))),
        }
    }

    pub(super) fn exported(
        &mut self,
        path: &str,
        name: &str,
        hops: usize,
    ) -> Result<Option<Found<'a>>> {
        if hops > MAX_HOPS {
            self.limited = true;
            return Ok(None);
        }
        // Barrels can lead to one module on many ways. The first visit of a
        // search already gives its answer.
        let first = self.exporting.is_empty();
        if !self.exporting.insert((path.to_owned(), name.to_owned())) {
            return Ok(None);
        }
        let found = self.export_of(path, name, hops);
        if first {
            self.exporting.clear();
        }
        found
    }

    fn export_of(&mut self, path: &str, name: &str, hops: usize) -> Result<Option<Found<'a>>> {
        let Some(unit) = self.units.get(path)? else {
            return Ok(None);
        };
        let root = |name: &str| unit.sem.scoping().get_root_binding(name);
        let mut stars = vec![];
        for s in &unit.program.body {
            match s {
                Statement::ExportNamedDeclaration(d) => {
                    if let Some(decl) = &d.declaration {
                        let mut found = false;
                        match decl {
                            Declaration::VariableDeclaration(v) => {
                                for v in &v.declarations {
                                    found |=
                                        v.id.get_binding_identifiers()
                                            .iter()
                                            .any(|id| id.name == name);
                                }
                            }
                            _ => found = decl.id().is_some_and(|id| id.name == name),
                        }
                        if found {
                            return Ok(root(name).map(|id| Found::Symbol(unit.clone(), id)));
                        }
                    }
                    for s in &d.specifiers {
                        if s.exported.name() != name {
                            continue;
                        }
                        let local = s.local.name().to_string();
                        return match &d.source {
                            Some(from) => self.module_export(path, &from.value, &local, hops),
                            None => match root(&local) {
                                Some(id) => self.follow_at(&unit, id, hops).map(Some),
                                None => Ok(None),
                            },
                        };
                    }
                }
                Statement::ExportDefaultDeclaration(d) if name == "default" => {
                    let id = match &d.declaration {
                        ExportDefaultDeclarationKind::FunctionDeclaration(f) => f.id.as_ref(),
                        ExportDefaultDeclarationKind::ClassDeclaration(c) => c.id.as_ref(),
                        _ => None,
                    };
                    if let Some(id) = id.and_then(|id| id.symbol_id.get()) {
                        return Ok(Some(Found::Symbol(unit.clone(), id)));
                    }
                    if let Some(e) = d.declaration.as_expression() {
                        if let Expression::Identifier(id) = e.get_inner_expression() {
                            if let Some(id) = unit.symbol(id) {
                                return self.follow_at(&unit, id, hops).map(Some);
                            }
                        }
                        return Ok(Some(Found::Value(unit.clone(), e)));
                    }
                    return Ok(Some(Found::Nameless(unit.clone(), &d.declaration)));
                }
                Statement::ExportAllDeclaration(d) => match &d.exported {
                    Some(alias) if alias.name() == name => {
                        return self.module_export(path, &d.source.value, "*", hops)
                    }
                    None if name != "default" => stars.push(d.source.value.to_string()),
                    _ => {}
                },
                _ => {}
            }
        }
        if let Some(value) = assigned_export(&unit, Some(name)) {
            return Ok(value.map(|value| Found::Value(unit.clone(), value)));
        }
        let mut found = None;
        for source in stars {
            if let Some(next) = self.module_export(path, &source, name, hops)? {
                if matches!(next, Found::External(..)) {
                    continue;
                }
                let same = match (&found, &next) {
                    (None, _) => true,
                    (Some(Found::Symbol(a, x)), Found::Symbol(b, y)) => a.path == b.path && x == y,
                    _ => false,
                };
                if !same {
                    return Ok(None);
                }
                found = Some(next);
            }
        }
        Ok(found)
    }

    /// What `require` returns for a CommonJS module that gives away a single
    /// value, such as a function. None if its names tell more, unless the value
    /// itself is called.
    pub(super) fn required(&mut self, path: &str, called: bool) -> Result<Option<Arg<'a>>> {
        let Some(unit) = self.units.get(path)? else {
            return Ok(None);
        };
        let Some(Some(value)) = assigned_export(&unit, None) else {
            return Ok(None);
        };
        let whole = matches!(
            value.get_inner_expression(),
            Expression::ObjectExpression(_)
        );
        if whole
            || !(called
                || unit
                    .sem
                    .nodes()
                    .iter()
                    .all(|n| !names_export(&unit, n.kind())))
        {
            return Ok(None);
        }
        self.found(Found::Value(unit, value)).map(Some)
    }

    pub(super) fn follow_symbol(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId) -> Result<Found<'a>> {
        self.follow_at(unit, id, 0)
    }

    fn follow_at(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId, hops: usize) -> Result<Found<'a>> {
        Ok(match self.imported_at(unit, id, hops)? {
            Some(found) => found,
            None => Found::Symbol(unit.clone(), id),
        })
    }

    pub(super) fn imported_symbol(
        &mut self,
        unit: &Rc<Unit<'a>>,
        id: SymbolId,
    ) -> Option<(Rc<Unit<'a>>, SymbolId)> {
        match self.imported(unit, id) {
            Ok(Some(Found::Symbol(unit, id))) => Some((unit, id)),
            Ok(_) => None,
            Err(e) => {
                self.error.get_or_insert(e);
                None
            }
        }
    }
}

/// The code gives the exports of a CommonJS module another name.
fn names_export(unit: &Unit, kind: AstKind) -> bool {
    let AstKind::AssignmentExpression(a) = kind else {
        return false;
    };
    let left = unit.slice(a.left.span());
    left.starts_with("module.exports.") || left.starts_with("module.exports[")
}

/// What the assignments of a CommonJS module leave under a name, or in place of
/// the whole module. None if there is nothing, and nothing inside if that is not
/// certain.
fn assigned_export<'a>(unit: &Unit<'a>, name: Option<&str>) -> Option<Option<&'a Expression<'a>>> {
    let targets = |a: &'a AssignmentExpression<'a>| {
        // Several targets can share one value.
        let mut lefts = vec![unit.slice(a.left.span())];
        let mut value = &a.right;
        while let Expression::AssignmentExpression(next) = value.get_inner_expression() {
            lefts.push(unit.slice(next.left.span()));
            value = &next.right;
        }
        (lefts, value)
    };
    let member = |left: &str, whole: &str| {
        let rest = left.strip_prefix(whole)?.strip_prefix('.')?;
        (Some(rest) == name).then_some(())
    };
    let mut found: Option<Option<&'a Expression<'a>>> = None;
    // The module gives another object away than the one behind `exports`.
    let mut apart = false;
    let mut top = HashSet::new();
    for s in &unit.program.body {
        let Statement::ExpressionStatement(s) = s else {
            continue;
        };
        let Expression::AssignmentExpression(a) = &s.expression else {
            continue;
        };
        top.insert(a.span);
        let (lefts, value) = targets(a);
        if lefts.contains(&"module.exports") {
            apart = !lefts.contains(&"exports");
            found = match value.get_inner_expression() {
                _ if name.is_none_or(|name| name == "default") => Some(Some(value)),
                // The last definition counts.
                Expression::ObjectExpression(o) => {
                    o.properties.iter().rev().find_map(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) if p.computed => Some(None),
                        ObjectPropertyKind::ObjectProperty(p) => {
                            let plain = p.kind == PropertyKind::Init;
                            let same = Some(unit.key(&p.key).as_str()) == name;
                            same.then(|| plain.then_some(&p.value))
                        }
                        // It can have the name as well.
                        ObjectPropertyKind::SpreadProperty(_) => Some(None),
                    })
                }
                _ => None,
            };
            continue;
        }
        let own = |left: &&str| {
            member(left, "module.exports").is_some() || !apart && member(left, "exports").is_some()
        };
        if lefts.iter().any(own) {
            found = Some(Some(value));
        }
    }
    // Code inside of a branch or a function can still replace it.
    let other = unit.sem.nodes().iter().any(|n| match n.kind() {
        AstKind::AssignmentExpression(a) => {
            let left = unit.slice(a.left.span());
            let own = left == "module.exports"
                || member(left, "module.exports").is_some()
                || member(left, "exports").is_some();
            own && !top
                .iter()
                .any(|span: &Span| span.contains_inclusive(a.span))
        }
        _ => false,
    });
    match other {
        true => Some(None),
        false => found,
    }
}
