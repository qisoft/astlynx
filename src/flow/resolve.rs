//! Binds names, members and imports to the declarations behind them.
use super::*;

const MAX_HOPS: usize = 12;

pub(super) enum Found<'a> {
    Symbol(Rc<Unit<'a>>, SymbolId),
    Value(Rc<Unit<'a>>, &'a Expression<'a>),
    Namespace(String),
    External(String, String),
}

pub(super) enum Member<'a> {
    Method(Rc<Def<'a>>, MethodDefinitionKind),
    Property(Rc<ClassRef<'a>>, &'a PropertyDefinition<'a>),
    /// Declared by a constructor parameter.
    Param(Rc<ClassRef<'a>>, &'a FormalParameter<'a>),
}

/// What a declaration position refers to.
pub(crate) enum Item<'a> {
    Callable(Rc<Def<'a>>),
    Class(Rc<ClassRef<'a>>),
    Field(Rc<ClassRef<'a>>, String),
    Symbol(Rc<Unit<'a>>, SymbolId),
}

fn callable<'a>(e: &'a Expression<'a>) -> Option<Callable<'a>> {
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
                        let class = || {
                            Rc::new(ClassRef {
                                unit: unit.clone(),
                                name: c.id.as_ref().map_or_else(String::new, |i| i.name.to_string()),
                                class: c,
                            })
                        };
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
                                                    && o.kind == m.kind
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
                                    None => Item::Field(class, unit.key(&p.key)),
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
                        let class = unit.sem.nodes().ancestor_kinds(node.id()).find_map(|k| {
                            match k {
                                AstKind::Class(c) => Some(c),
                                _ => None,
                            }
                        });
                        if let Some(c) = class {
                            return Ok(Some(Item::Field(
                                self.class_ref(&unit, c),
                                id.name.to_string(),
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
                    let Some(id) = v
                        .id
                        .get_binding_identifier()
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
                        if let Val::Func(c) = &value.val {
                            let d = &c.def;
                            return Ok(Some(Item::Callable(Rc::new(Def {
                                unit: d.unit.clone(),
                                name: id.name.to_string(),
                                at: d.at,
                                span: v.span,
                                call: d.call.clone(),
                                class: None,
                            }))));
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
        })
    }

    /// A frame for code outside of the walked activations.
    pub(super) fn outside(
        &mut self,
        unit: &Rc<Unit<'a>>,
        module: bool,
        this: Option<Arg<'a>>,
    ) -> Rc<Frame<'a>> {
        Rc::new(Frame {
            id: 0,
            unit: unit.clone(),
            parent: None,
            binds: Default::default(),
            this,
            returns: Default::default(),
            active: Cell::new(false),
            module,
        })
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
        let blank = Arg {
            id: label.clone(),
            home,
            ..Arg::unknown()
        };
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
                Arg::new(Val::Func(Rc::new(Closure {
                    def: Rc::new(Def {
                        unit: unit.clone(),
                        name,
                        at,
                        span: f.span,
                        call: Callable::Function(f),
                        class: None,
                    }),
                    scope: None,
                    this: None,
                    called: Cell::new(false),
                })))
            }
            AstKind::Class(c) => Arg::new(Val::Class(self.class_ref(unit, c))),
            AstKind::ImportSpecifier(_)
            | AstKind::ImportDefaultSpecifier(_)
            | AstKind::ImportNamespaceSpecifier(_) => match self.imported(unit, id)? {
                Some(found) => self.found(found)?,
                None => blank,
            },
            AstKind::TSEnumDeclaration(_) => {
                Arg::object(Kind::Builtin, label.clone(), Home::Local)
            }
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
                    if !matches!(value.val, Val::Object(_)) {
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
        self.globals.insert(key, value.clone());
        Ok(value)
    }

    fn initializer(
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
        self.from_module(&unit.path.clone(), &source, &name, 0)
    }

    pub(super) fn from_module(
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
                                    found |= v
                                        .id
                                        .get_binding_identifiers()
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
                            Some(from) => self.from_module(path, &from.value, &local, hops),
                            None => match root(&local) {
                                Some(id) => self.follow_symbol(&unit, id).map(Some),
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
                                return self.follow_symbol(&unit, id).map(Some);
                            }
                        }
                        return Ok(Some(Found::Value(unit.clone(), e)));
                    }
                    return Ok(None);
                }
                Statement::ExportAllDeclaration(d) => match &d.exported {
                    Some(alias) if alias.name() == name => {
                        return self.from_module(path, &d.source.value, "*", hops)
                    }
                    None if name != "default" => stars.push(d.source.value.to_string()),
                    _ => {}
                },
                Statement::ExpressionStatement(s) => {
                    let Expression::AssignmentExpression(a) = &s.expression else {
                        continue;
                    };
                    let left = unit.slice(a.left.span());
                    if left == "module.exports" {
                        if name == "default" {
                            return Ok(Some(Found::Value(unit.clone(), &a.right)));
                        }
                        if let Expression::ObjectExpression(o) = &a.right {
                            for p in &o.properties {
                                if let ObjectPropertyKind::ObjectProperty(p) = p {
                                    if unit.key(&p.key) == name {
                                        return Ok(Some(Found::Value(unit.clone(), &p.value)));
                                    }
                                }
                            }
                        }
                    } else if left
                        .strip_prefix("module.exports.")
                        .or_else(|| left.strip_prefix("exports."))
                        == Some(name)
                    {
                        return Ok(Some(Found::Value(unit.clone(), &a.right)));
                    }
                }
                _ => {}
            }
        }
        let mut found = None;
        for source in stars {
            if let Some(next) = self.from_module(path, &source, name, hops)? {
                if matches!(next, Found::External(..)) {
                    continue;
                }
                if found.is_some() {
                    return Ok(None);
                }
                found = Some(next);
            }
        }
        Ok(found)
    }

    fn follow_symbol(&mut self, unit: &Rc<Unit<'a>>, id: SymbolId) -> Result<Found<'a>> {
        Ok(match self.imported(unit, id)? {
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

    pub(super) fn superclass(&mut self, class: &Rc<ClassRef<'a>>) -> Option<Arg<'a>> {
        let base = class.class.super_class.as_ref()?;
        let result = match base.get_inner_expression() {
            Expression::Identifier(id) => match class.unit.symbol(id) {
                Some(symbol) => self.symbol(&class.unit, symbol),
                None => Ok(Arg::object(
                    Kind::Unknown,
                    id.name.to_string(),
                    Home::Global,
                )),
            },
            _ => Ok(Arg::unknown()),
        };
        result.map_err(|e| self.error.get_or_insert(e)).ok()
    }

    /// Instance member by name, including inherited ones.
    pub(super) fn class_member(
        &mut self,
        class: &Rc<ClassRef<'a>>,
        name: &str,
        setter: bool,
    ) -> Option<Member<'a>> {
        let mut class = class.clone();
        for _ in 0..8 {
            if let Some(found) = own_member(&class, name, false, setter) {
                return Some(found);
            }
            match self.superclass(&class)?.val {
                Val::Class(next) => class = next,
                _ => return None,
            }
        }
        None
    }

    pub(super) fn member(&mut self, object: &Arg<'a>, name: &str) -> Arg<'a> {
        let part = object.part(&format!(".{name}"));
        match &object.val {
            Val::Object(Kind::Literal(shape)) => {
                if let Some(value) = shape.props.borrow().get(name) {
                    let mut value = value.clone();
                    if object.home != Home::Local
                        && !matches!(value.val, Val::Func(_) | Val::Any(_) | Val::Object(_))
                    {
                        // Other code can assign the property of a shared object.
                        value.val = Val::Unknown;
                        if value.id.is_empty() {
                            (value.id, value.home) = (part.id, part.home);
                        }
                    }
                    if let (Val::Func(c), None) = (&value.val, name.strip_prefix('#')) {
                        if c.this.is_none() && !c.def.call.arrow() {
                            value.val = Val::Func(Rc::new(Closure {
                                def: c.def.clone(),
                                scope: c.scope.clone(),
                                this: Some(object.clone()),
                                called: Cell::new(false),
                            }));
                        }
                    }
                    return value;
                }
                if object.home == Home::Local && object.exact && !shape.open.get() {
                    return Arg::new(Val::Undefined);
                }
                part
            }
            Val::Object(Kind::Instance(class, _)) => {
                let class = class.clone();
                self.instance_member(object, &class, name, part)
            }
            Val::Class(class) => match own_member(class, name, true, false) {
                Some(Member::Method(def, MethodDefinitionKind::Method)) => closure_of(def, None),
                Some(Member::Property(owner, p)) => {
                    let value = p
                        .value
                        .as_ref()
                        .map(|v| self.initializer(&owner.unit, v, true, None));
                    let mut value = self.settle(value).unwrap_or_else(Arg::unknown);
                    if !matches!(value.val, Val::Func(_)) {
                        if !p.readonly && !matches!(value.val, Val::Object(_)) {
                            value.val = Val::Unknown;
                        }
                        value.id = format!("{}::{}.{name}", owner.unit.path, owner.name);
                        value.home = Home::Module;
                    }
                    value
                }
                _ => part,
            },
            Val::Object(Kind::Namespace(path)) => {
                let found = self.exported(path, name, 0);
                let value = match self.settle(Some(found)).flatten() {
                    Some(found) => {
                        let value = self.found(found);
                        self.settle(Some(value))
                    }
                    None => None,
                };
                value.unwrap_or(part)
            }
            Val::Object(Kind::External(module, base)) => {
                let full = if base == "*" {
                    name.to_owned()
                } else {
                    format!("{base}.{name}")
                };
                let kind = Kind::External(module.clone(), full);
                Arg {
                    val: Val::Object(kind),
                    ..part
                }
            }
            Val::Object(Kind::Interface(unit, ty)) => {
                let (unit, ty) = (unit.clone(), ty.clone());
                match self.interface_member(&unit, &ty, name) {
                    Some(kind) if !matches!(kind, Kind::Unknown) => Arg {
                        val: Val::Object(kind),
                        ..part
                    },
                    _ => part,
                }
            }
            _ => part,
        }
    }

    fn settle<T>(&mut self, value: Option<Result<T>>) -> Option<T> {
        match value? {
            Ok(value) => Some(value),
            Err(e) => {
                self.error.get_or_insert(e);
                None
            }
        }
    }

    fn instance_member(
        &mut self,
        object: &Arg<'a>,
        class: &Rc<ClassRef<'a>>,
        name: &str,
        part: Arg<'a>,
    ) -> Arg<'a> {
        match self.class_member(class, name, false) {
            Some(Member::Method(def, MethodDefinitionKind::Method)) => {
                closure_of(def, Some(object.clone()))
            }
            Some(Member::Method(def, _)) => {
                // The value of an accessor comes from its return type.
                let ty = match &def.call {
                    Callable::Function(f) => f.return_type.as_ref(),
                    _ => None,
                };
                match ty.map(|t| self.type_kind(&def.unit, &t.type_annotation)) {
                    Some(kind) if !matches!(kind, Kind::Unknown) => Arg {
                        val: Val::Object(kind),
                        ..part
                    },
                    _ => part,
                }
            }
            Some(Member::Property(owner, p)) => {
                if let Some(call) = p.value.as_ref().and_then(callable) {
                    let def = Rc::new(Def {
                        unit: owner.unit.clone(),
                        name: name.into(),
                        at: p.key.span().start,
                        span: p.span,
                        call,
                        class: Some(owner),
                    });
                    return closure_of(def, Some(object.clone()));
                }
                let kind = p
                    .type_annotation
                    .as_ref()
                    .map_or(Kind::Unknown, |t| {
                        self.type_kind(&owner.unit, &t.type_annotation)
                    });
                let mut out = part;
                let value = match (&kind, &p.value) {
                    (Kind::Unknown | Kind::Interface(..), Some(init)) => {
                        let value =
                            self.initializer(&owner.unit, init, false, Some(object.clone()));
                        self.settle(Some(value))
                    }
                    _ => None,
                };
                out.val = match value.map(|v| v.val) {
                    Some(Val::Object(Kind::Literal(shape))) => {
                        // Methods may add or replace properties at any time.
                        shape.open.set(true);
                        Val::Object(Kind::Literal(shape))
                    }
                    Some(v @ (Val::Object(_) | Val::Func(_))) => v,
                    Some(v) if p.readonly => v,
                    _ if !matches!(kind, Kind::Unknown) => Val::Object(kind),
                    _ => Val::Unknown,
                };
                out
            }
            Some(Member::Param(owner, p)) => {
                let mut out = part;
                if let Some(t) = &p.pattern.type_annotation {
                    let kind = self.type_kind(&owner.unit, &t.type_annotation);
                    if !matches!(kind, Kind::Unknown) {
                        out.val = Val::Object(kind);
                    }
                }
                out
            }
            None => {
                let mut class = class.clone();
                for _ in 0..8 {
                    match self.superclass(&class).map(|b| b.val) {
                        Some(Val::Class(next)) => class = next,
                        Some(Val::Object(Kind::External(module, base))) => {
                            return Arg {
                                val: Val::Object(Kind::External(module, format!("{base}.{name}"))),
                                ..part
                            }
                        }
                        _ => break,
                    }
                }
                part
            }
        }
    }

    fn interface_member(&mut self, unit: &Rc<Unit<'a>>, ty: &str, name: &str) -> Option<Kind<'a>> {
        let id = unit.sem.scoping().get_root_binding(ty)?;
        let AstKind::TSInterfaceDeclaration(decl) = unit.declaration(id).1 else {
            return None;
        };
        for s in &decl.body.body {
            if let TSSignature::TSPropertySignature(p) = s {
                if unit.key(&p.key) == name && !p.optional {
                    return Some(
                        self.type_kind(unit, &p.type_annotation.as_ref()?.type_annotation),
                    );
                }
            }
        }
        None
    }

    /// Functions that a computed key can select.
    pub(super) fn choices(&mut self, object: &Arg<'a>, shape: &Rc<Shape<'a>>) -> Arg<'a> {
        let mut found: Vec<_> = shape
            .props
            .borrow()
            .iter()
            .filter_map(|(k, a)| match &a.val {
                Val::Func(c) => Some((k.clone(), c.clone())),
                _ => None,
            })
            .collect();
        found.sort_by_key(|(_, c)| (c.def.unit.path.clone(), c.def.at));
        let mut out = object.part("[]");
        if !found.is_empty() {
            out.exact = false;
            out.val = Val::Any(Rc::new(Choice {
                functions: found.into_iter().map(|(_, c)| c).collect(),
                globals: vec![],
                open: shape.open.get(),
            }));
        }
        out
    }

    pub(super) fn type_kind(&mut self, unit: &Rc<Unit<'a>>, ty: &'a TSType<'a>) -> Kind<'a> {
        self.typed(unit, ty, 0)
    }

    fn typed(&mut self, unit: &Rc<Unit<'a>>, ty: &'a TSType<'a>, depth: usize) -> Kind<'a> {
        if depth > 5 {
            return Kind::Unknown;
        }
        match ty {
            TSType::TSArrayType(_) | TSType::TSTupleType(_) => Kind::Array,
            TSType::TSStringKeyword(_)
            | TSType::TSNumberKeyword(_)
            | TSType::TSBooleanKeyword(_)
            | TSType::TSBigIntKeyword(_)
            | TSType::TSSymbolKeyword(_)
            | TSType::TSLiteralType(_)
            | TSType::TSTemplateLiteralType(_) => Kind::Builtin,
            TSType::TSTypeOperatorType(t) => self.typed(unit, &t.type_annotation, depth + 1),
            TSType::TSParenthesizedType(t) => self.typed(unit, &t.type_annotation, depth + 1),
            TSType::TSUnionType(u) => {
                let mut kinds = u
                    .types
                    .iter()
                    .filter(|t| {
                        !matches!(t, TSType::TSUndefinedKeyword(_) | TSType::TSNullKeyword(_))
                    })
                    .map(|t| self.typed(unit, t, depth + 1))
                    .collect::<Vec<_>>();
                if kinds.len() == 1 || kinds.iter().all(|k| matches!(k, Kind::Builtin)) {
                    kinds.pop().unwrap_or(Kind::Unknown)
                } else {
                    Kind::Unknown
                }
            }
            TSType::TSIntersectionType(u) => u
                .types
                .iter()
                .map(|t| self.typed(unit, t, depth + 1))
                .find(|k| !matches!(k, Kind::Unknown))
                .unwrap_or(Kind::Unknown),
            TSType::TSTypeReference(r) => {
                let inner = r.type_arguments.as_ref().and_then(|a| a.params.first());
                let TSTypeName::IdentifierReference(id) = &r.type_name else {
                    return Kind::Unknown;
                };
                let Some(symbol) = unit.symbol(id) else {
                    return match id.name.as_str() {
                        "Array" | "ReadonlyArray" => Kind::Array,
                        "Map" | "WeakMap" | "ReadonlyMap" => Kind::Map,
                        "Set" | "WeakSet" | "ReadonlySet" => Kind::Set,
                        "Promise" | "PromiseLike" => {
                            let kind =
                                inner.map_or(Kind::Unknown, |t| self.typed(unit, t, depth + 1));
                            Kind::Promise(Rc::new(match kind {
                                Kind::Unknown => Arg::unknown(),
                                kind => Arg {
                                    exact: false,
                                    ..Arg::object(kind, String::new(), Home::Local)
                                },
                            }))
                        }
                        "Readonly" | "NonNullable" | "Required" | "Partial" | "Awaited" => {
                            inner.map_or(Kind::Unknown, |t| self.typed(unit, t, depth + 1))
                        }
                        "Date" | "RegExp" | "Error" | "URL" | "URLSearchParams" | "String"
                        | "Number" | "Uint8Array" | "ArrayBuffer" => Kind::Builtin,
                        _ => Kind::Unknown,
                    };
                };
                let found = self.follow_symbol(unit, symbol);
                match self.settle(Some(found)) {
                    Some(Found::Symbol(unit, id)) => match unit.declaration(id).1 {
                        AstKind::Class(c) => Kind::Instance(self.class_ref(&unit, c), true),
                        AstKind::TSInterfaceDeclaration(d) => {
                            Kind::Interface(unit.clone(), d.id.name.to_string())
                        }
                        AstKind::TSTypeAliasDeclaration(d) => {
                            self.typed(&unit, &d.type_annotation, depth + 1)
                        }
                        AstKind::TSEnumDeclaration(_) => Kind::Builtin,
                        _ => Kind::Unknown,
                    },
                    Some(Found::External(module, name)) => Kind::External(module, name),
                    _ => Kind::Unknown,
                }
            }
            _ => Kind::Unknown,
        }
    }

    /// Methods of project classes that extend or implement the declared type.
    pub(super) fn implementers(
        &mut self,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        name: &str,
    ) -> Result<(Vec<Rc<Def<'a>>>, bool)> {
        let mut out: Vec<Rc<Def<'a>>> = vec![];
        let mut pending = vec![(unit.path.clone(), ty.to_owned())];
        let mut seen: HashSet<_> = pending.iter().cloned().collect();
        let mut more = false;
        while let Some((path, ty)) = pending.pop() {
            if ty.is_empty() {
                continue;
            }
            let rows = self.units.graph.rows("implementations", &ty, None, 33)?;
            more |= rows.len() > 32;
            for row in rows.iter().take(32) {
                let Some(unit) = self.units.get(strv(row, "path"))? else {
                    more = true;
                    continue;
                };
                let at = unit
                    .offset(
                        row["line"].as_u64().unwrap_or(1) as usize,
                        row["column"].as_u64().unwrap_or(1) as usize,
                    )
                    .unwrap_or(0);
                let class = unit
                    .sem
                    .nodes()
                    .iter()
                    .filter_map(|n| match n.kind() {
                        AstKind::Class(c)
                            if c.span.start <= at && at < c.body.span.start =>
                        {
                            Some(c)
                        }
                        _ => None,
                    })
                    .last();
                let Some(class) = class else { continue };
                let mut parents = vec![];
                if let Some(Expression::Identifier(id)) = &class.super_class {
                    parents.push(id);
                }
                for item in &class.implements {
                    if let TSTypeName::IdentifierReference(id) = &item.expression {
                        parents.push(id);
                    }
                }
                let mut matches = false;
                for id in parents {
                    let Some(symbol) = unit.symbol(id) else {
                        continue;
                    };
                    if let Found::Symbol(u, id) = self.follow_symbol(&unit, symbol)? {
                        matches |= u.path == path && u.sem.scoping().symbol_name(id) == ty;
                    }
                }
                if !matches {
                    continue;
                }
                let class = self.class_ref(&unit, class);
                if seen.insert((unit.path.clone(), class.name.clone())) {
                    pending.push((unit.path.clone(), class.name.clone()));
                }
                if let Some(Member::Method(def, MethodDefinitionKind::Method)) =
                    own_member(&class, name, false, false)
                {
                    if def.call.body().is_some() {
                        if out.len() < 6 {
                            out.push(def);
                        } else {
                            more = true;
                        }
                    }
                }
            }
        }
        out.sort_by_key(|d| (d.unit.path.clone(), d.at));
        Ok((out, more))
    }
}

pub(super) fn closure_of<'a>(def: Rc<Def<'a>>, this: Option<Arg<'a>>) -> Arg<'a> {
    Arg::new(Val::Func(Rc::new(Closure {
        def,
        scope: None,
        this,
        called: Cell::new(false),
    })))
}

fn method<'a>(class: &Rc<ClassRef<'a>>, m: &'a MethodDefinition<'a>) -> Rc<Def<'a>> {
    Rc::new(Def {
        unit: class.unit.clone(),
        name: class.unit.key(&m.key),
        at: m.key.span().start,
        span: m.span,
        call: Callable::Function(&m.value),
        class: Some(class.clone()),
    })
}

pub(super) fn constructor<'a>(class: &Rc<ClassRef<'a>>) -> Option<Rc<Def<'a>>> {
    class.class.body.body.iter().find_map(|item| match item {
        ClassElement::MethodDefinition(m)
            if m.kind == MethodDefinitionKind::Constructor && m.value.body.is_some() =>
        {
            Some(method(class, m))
        }
        _ => None,
    })
}

pub(super) fn own_member<'a>(
    class: &Rc<ClassRef<'a>>,
    name: &str,
    statics: bool,
    setter: bool,
) -> Option<Member<'a>> {
    let unit = &class.unit;
    let mut declared = None;
    for item in &class.class.body.body {
        match item {
            ClassElement::MethodDefinition(m)
                if m.r#static == statics && unit.key(&m.key) == name =>
            {
                if m.kind == MethodDefinitionKind::Constructor {
                    continue;
                }
                if (m.kind == MethodDefinitionKind::Set) != setter {
                    continue;
                }
                let found = Member::Method(method(class, m), m.kind);
                if m.value.body.is_some() {
                    return Some(found);
                }
                declared = Some(found);
            }
            ClassElement::PropertyDefinition(p)
                if !setter && p.r#static == statics && unit.key(&p.key) == name =>
            {
                return Some(Member::Property(class.clone(), p));
            }
            _ => {}
        }
    }
    if declared.is_none() && !statics && !setter {
        let ctor = constructor(class)?;
        for p in &ctor.call.params().items {
            if (p.accessibility.is_some() || p.readonly)
                && p.pattern
                    .get_binding_identifier()
                    .is_some_and(|id| id.name == name)
            {
                return Some(Member::Param(class.clone(), p));
            }
        }
    }
    declared
}
