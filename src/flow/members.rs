//! Members of classes, objects and modules, inherited ones included.
use super::{resolve::callable, *};

pub(super) enum Member<'a> {
    Method(Rc<Def<'a>>, MethodDefinitionKind),
    Property(Rc<ClassRef<'a>>, &'a PropertyDefinition<'a>),
    /// Declared by a constructor parameter.
    Param(Rc<ClassRef<'a>>, &'a FormalParameter<'a>),
}

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn superclass(&mut self, class: &Rc<ClassRef<'a>>) -> Option<Arg<'a>> {
        let base = class.class.super_class.as_ref()?;
        let result = match base.get_inner_expression() {
            Expression::Identifier(id) => match class.unit.symbol(id) {
                Some(symbol) => match class.scope.as_ref().and_then(|s| s.find(symbol)) {
                    Some((_, value)) => Ok(value),
                    None => self.symbol(&class.unit, symbol),
                },
                None => Ok(Arg::object(
                    Kind::Unknown,
                    id.name.to_string(),
                    Home::Global,
                )),
            },
            // The class of a namespace import.
            Expression::StaticMemberExpression(m) => match &m.object {
                Expression::Identifier(id) => match class.unit.symbol(id) {
                    Some(symbol) => {
                        let object = self.symbol(&class.unit, symbol);
                        object.map(|object| self.member(&object, &m.property.name))
                    }
                    None => Ok(Arg::unknown()),
                },
                _ => Ok(Arg::unknown()),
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

    /// Every setter of a class and its bases that no other member hides.
    pub(super) fn class_setters(
        &mut self,
        class: Rc<ClassRef<'a>>,
        statics: bool,
    ) -> Vec<Rc<Def<'a>>> {
        let mut out: Vec<Rc<Def<'a>>> = vec![];
        let mut seen = HashSet::new();
        let mut class = class;
        for _ in 0..8 {
            for item in &class.class.body.body {
                let ClassElement::MethodDefinition(m) = item else {
                    continue;
                };
                let name = class.unit.key(&m.key);
                let own = m.kind == MethodDefinitionKind::Set && m.r#static == statics;
                if !own || name.starts_with('#') || !seen.insert(name.clone()) {
                    continue;
                }
                if let Some(Member::Method(def, MethodDefinitionKind::Set)) =
                    own_member(&class, &name, statics, true)
                {
                    out.push(def);
                }
            }
            match self.superclass(&class).map(|b| b.val) {
                Some(Val::Class(next)) => class = next,
                _ => break,
            }
        }
        out
    }

    /// Static member by name. A class inherits those of its base.
    pub(super) fn static_member(
        &mut self,
        class: &Rc<ClassRef<'a>>,
        name: &str,
        setter: bool,
    ) -> Option<Member<'a>> {
        let mut class = class.clone();
        for _ in 0..8 {
            if let Some(found) = own_member(&class, name, true, setter) {
                return Some(found);
            }
            match self.superclass(&class)?.val {
                Val::Class(next) => class = next,
                _ => return None,
            }
        }
        None
    }

    /// The class around a piece of code, and whether it is in a static member.
    pub(super) fn lexical_class(
        &self,
        unit: &Rc<Unit<'a>>,
        at: Span,
    ) -> Option<(Rc<ClassRef<'a>>, bool)> {
        let class = unit.sem.nodes().iter().filter_map(|n| match n.kind() {
            AstKind::Class(c) if c.body.span.contains_inclusive(at) => Some(c),
            _ => None,
        });
        let class = class.min_by_key(|c| c.span.size())?;
        let item = class
            .body
            .body
            .iter()
            .find(|i| i.span().contains_inclusive(at));
        let fixed = item.is_some_and(|i| i.r#static());
        Some((self.class_ref(unit, class), fixed))
    }

    /// `super.name` starts at the base of the class that contains the code,
    /// whatever class the object has.
    pub(super) fn super_member(
        &mut self,
        f: &Rc<Frame<'a>>,
        name: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let this = f.this.clone().unwrap_or_else(Arg::unknown);
        let part = this.part(&format!(".{name}"));
        let Some((owner, fixed)) = self.lexical_class(&f.unit, span) else {
            return Ok(part);
        };
        let base = match self.superclass(&owner).map(|b| b.val) {
            Some(Val::Class(base)) => base,
            Some(Val::Object(Kind::External(module, base))) => {
                return Ok(Arg {
                    val: Val::Object(Kind::External(module, format!("{base}.{name}"))),
                    ..part
                })
            }
            _ => return Ok(part),
        };
        let found = match fixed {
            true => self.static_member(&base, name, false),
            false => self.class_member(&base, name, false),
        };
        Ok(match found {
            Some(Member::Method(def, MethodDefinitionKind::Get)) => {
                let link = self.link(&f.unit, span);
                self.enter_call(&def, None, Some(this), &[], link, cx, walk::Use::Value)?
            }
            Some(Member::Method(def, MethodDefinitionKind::Method)) => closure_of(def, Some(this)),
            _ => part,
        })
    }

    pub(super) fn member(&mut self, object: &Arg<'a>, name: &str) -> Arg<'a> {
        if let Some(parts) = object.either() {
            let all = parts.iter().map(|part| self.member(part, name));
            let mut out = all.reduce(Arg::join).unwrap_or_else(Arg::unknown);
            if !out.exact {
                out.fresh.extend(object.choosing());
            }
            return out;
        }
        let value = self.declared_member(object, name);
        let replaced = self.replaced.get(&(bare(&object.id), name.to_owned()));
        match replaced.filter(|_| of_class(object) && object.state().is_none()) {
            Some(other) => value.join(other.clone()),
            None => value,
        }
    }

    /// An instance or a class gets a function, or something else in place of a
    /// declared one.
    pub(super) fn replace_member(&mut self, object: &Arg<'a>, name: &str, value: &Arg<'a>) {
        let method = match &object.val {
            Val::Object(Kind::Instance(class, _, None)) => self.class_member(class, name, false),
            Val::Class(class) => self.static_member(class, name, false),
            _ => return,
        };
        let method = matches!(method, Some(Member::Method(..)));
        let known = matches!(value.val, Val::Func(_) | Val::Any(_));
        if known || method {
            let key = (bare(&object.id), name.to_owned());
            let value = match self.replaced.remove(&key) {
                Some(old) => old.join(value.clone()),
                None => value.clone(),
            };
            self.replaced.insert(key, value);
            self.epoch += 1;
        }
    }

    /// Write a field of an instance that this walk has created.
    pub(super) fn write_field(
        &mut self,
        object: &Arg<'a>,
        name: Option<&str>,
        value: &Arg<'a>,
        cx: &Cx,
    ) {
        let (Val::Object(Kind::Instance(..)), Some(state)) = (&object.val, object.state()) else {
            return;
        };
        let state = state.clone();
        self.epoch += 1;
        let Some(name) = name else {
            state.blur();
            return state.mix(value.sources());
        };
        let certain = object.exact && self.certain(&state, cx);
        if !certain && state.prop(name).is_none() {
            let old = self.member(object, name);
            state.put(name.into(), old);
        }
        state.write(name.into(), value.clone(), certain);
    }

    /// Delete a field of an instance that this walk has created. What the
    /// class declares for all of them shows again.
    pub(super) fn unset_field(&mut self, object: &Arg<'a>, name: Option<&str>, cx: &Cx) {
        let (Val::Object(Kind::Instance(class, ..)), Some(state)) = (&object.val, object.state())
        else {
            return;
        };
        let (class, state) = (class.clone(), state.clone());
        self.epoch += 1;
        let Some(name) = name else {
            return state.blur();
        };
        let certain = object.exact && self.certain(&state, cx);
        let old = match certain {
            true => None,
            false => Some(self.member(object, name)),
        };
        state.forget(name);
        let shared = matches!(
            self.class_member(&class, name, false),
            Some(Member::Method(..))
        );
        let next = match shared {
            true => None,
            // Its method shows again. It is not followed here.
            false if self.shares(&class, name) => Some(Arg::unknown()),
            false => Some(Arg::new(Val::Undefined)),
        };
        if let Some(old) = old {
            let next = next.unwrap_or_else(|| self.member(object, name));
            state.write(name.into(), old.join(next), false);
        } else if let Some(next) = next {
            state.put(name.into(), next);
            // A copy of the object does not get it at all.
            state.doubt(name);
        }
    }

    /// A class or one of its bases has a method or an accessor with the name,
    /// also if a field hides it.
    fn shares(&mut self, class: &Rc<ClassRef<'a>>, name: &str) -> bool {
        let mut class = class.clone();
        for _ in 0..8 {
            let shared = class.class.body.body.iter().any(|item| {
                matches!(item, ClassElement::MethodDefinition(m)
                    if !m.r#static && class.unit.key(&m.key) == name)
            });
            match self.superclass(&class).map(|base| base.val) {
                _ if shared => return true,
                Some(Val::Class(next)) => class = next,
                Some(_) => return true,
                None => return false,
            }
        }
        true
    }

    /// Other code can reach the object. It may change everything in it.
    pub(super) fn publish(&mut self, value: &Arg<'a>) {
        let mut seen = HashSet::new();
        let mut next: Vec<_> = value.state().cloned().into_iter().collect();
        while let Some(shape) = next.pop() {
            if !seen.insert(Rc::as_ptr(&shape)) {
                continue;
            }
            self.work += 1 + shape.len();
            if !shape.is_open() {
                shape.publish();
                self.epoch += 1;
            }
            next.extend(shape.parts().iter().cloned());
            let parts = shape.entries().into_iter();
            next.extend(parts.filter_map(|(_, part)| part.state().cloned()));
        }
    }

    /// An object that becomes a part of another one lives as long.
    pub(super) fn settle_in(&mut self, value: &mut Arg<'a>, object: &Arg<'a>, name: &str) {
        if value.home != Home::Local || !matches!(value.val, Val::Object(_)) {
            return;
        }
        let part = object.part(&format!(".{name}"));
        (value.id, value.home) = (part.id, part.home);
        self.settle_parts(value, 0);
    }

    /// The same for everything that the object already holds.
    pub(super) fn settle_parts(&mut self, object: &Arg<'a>, depth: usize) {
        let Some(shape) = object.shared().filter(|_| depth < MAX_DEPTH).cloned() else {
            return;
        };
        let parts = match shape.parts() {
            [] => std::slice::from_ref(&shape),
            parts => parts,
        };
        for shape in parts {
            self.work += 1 + shape.len();
            for (name, mut value) in shape.entries() {
                if value.home == Home::Local && matches!(value.val, Val::Object(_)) {
                    let part = object.part(&format!(".{name}"));
                    (value.id, value.home) = (part.id, part.home);
                    shape.put(name, value.clone());
                    self.settle_parts(&value, depth + 1);
                }
            }
        }
    }

    fn declared_member(&mut self, object: &Arg<'a>, name: &str) -> Arg<'a> {
        let part = object.part(&format!(".{name}"));
        match &object.val {
            Val::Object(Kind::Literal(shape)) => {
                if let Some(mut value) = shape.prop(name) {
                    if !(shape.parts().is_empty() || value.exact) {
                        value.fresh.extend(object.choosing());
                    }
                    if object.home != Home::Local
                        && !matches!(value.val, Val::Func(_) | Val::Any(_) | Val::Object(_))
                    {
                        // Other code can assign the property of a shared object.
                        value.val = Val::Unknown;
                        if value.id.is_empty() {
                            (value.id, value.home) = (part.id.clone(), part.home);
                        }
                    }
                    if !name.starts_with('#') {
                        value = attached(value, object);
                    }
                    if self.stale(shape, name) {
                        // Another round or other code may have replaced it.
                        value = value.join(Arg::stored(part.id, part.home));
                    }
                    return value;
                }
                let getter = shape.has_getter(name);
                let changed = self.stale(shape, name);
                let known = !shape.is_open() && !getter && !changed;
                if object.home == Home::Local && object.exact && known {
                    return match builtin::INHERITED.contains(&name) {
                        // Every literal has it from Object.prototype.
                        true => Arg::stored(format!("Object.prototype.{name}"), Home::Global),
                        false => Arg::new(Val::Undefined),
                    };
                }
                part
            }
            Val::Object(Kind::Request(shape)) if name == "headers" => {
                shape.prop(name).unwrap_or(part)
            }
            Val::Object(Kind::Instance(class, ..)) => {
                let class = class.clone();
                self.instance_member(object, &class, name, part)
            }
            Val::Class(class) => match self.static_member(class, name, false) {
                Some(Member::Method(def, MethodDefinitionKind::Method)) => {
                    self.method_of(def, object, class)
                }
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
                        self.settle_parts(&value, 0);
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

    /// Other code may have written the property since the walk saw the object.
    fn stale(&self, shape: &Shape<'a>, name: &str) -> bool {
        let era = self.here.era;
        era > 0 && shape.is_older(era) && self.units.rewritten(name)
    }

    /// A method read from an object. A class can bind its methods, which
    /// shows as an assignment of the name, a decorator or a helper.
    fn method_of(&self, def: Rc<Def<'a>>, object: &Arg<'a>, class: &ClassRef<'a>) -> Arg<'a> {
        let decorated = |c: &ClassRef| {
            let mut items = c.class.body.body.iter();
            !c.class.decorators.is_empty()
                || items.any(|i| {
                    matches!(i, ClassElement::MethodDefinition(m)
                        if m.span == def.span && !m.decorators.is_empty())
                })
        };
        let helped = |c: &ClassRef| {
            let mut items = c.class.body.body.iter();
            items.any(|i| {
                matches!(i, ClassElement::MethodDefinition(m)
                    if m.kind == MethodDefinitionKind::Constructor
                        && c.unit.slice(m.span).to_ascii_lowercase().contains("bind"))
            })
        };
        let owner = def.class.as_deref().unwrap_or(class);
        let bound = self.units.assigned(&def.name)
            || [class, owner]
                .into_iter()
                .any(|c| decorated(c) || helped(c));
        let mut closure = Closure::new(def.clone(), None, Some(object.clone()));
        if bound {
            closure.bind = Bind::Maybe;
        }
        Arg::new(Val::Func(Rc::new(closure)))
    }

    pub(super) fn settle<T>(&mut self, value: Option<Result<T>>) -> Option<T> {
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
        let state = object.state().cloned();
        let held = state.as_ref().and_then(|state| state.prop(name));
        let own = object.home == Home::Local
            && state.is_some_and(|state| !state.is_open() && !self.stale(&state, name));
        let first = held.clone();
        let known = |v: &Arg| matches!(v.val, Val::Object(_) | Val::Func(_) | Val::Any(_));
        let member = self.class_member(class, name, false);
        let method = matches!(member, Some(Member::Method(..)));
        // A definite null is a value as well. Only the declaration has code.
        let gone = |v: &Arg| matches!(v.val, Val::Undefined | Val::Null);
        let held = match held {
            Some(value) if own && (known(&value) || method || gone(&value)) => {
                return attached(value, object)
            }
            // Other code may have replaced it.
            Some(value) if object.home == Home::Local && known(&value) => {
                return attached(value, object).join(Arg::stored(part.id, part.home));
            }
            held => held.filter(known),
        };
        match member {
            Some(Member::Method(def, MethodDefinitionKind::Method)) => {
                self.method_of(def, object, class)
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
                if let Some(def) = field(&owner, p) {
                    let declared = self.method_of(def, object, class);
                    // Something else has taken its place.
                    return match first {
                        Some(other) => declared.join(other).join(Arg::unknown()),
                        None => declared,
                    };
                }
                let kind = p.type_annotation.as_ref().map_or(Kind::Unknown, |t| {
                    self.type_kind(&owner.unit, &t.type_annotation)
                });
                let mut out = part;
                let value = match (&kind, &p.value) {
                    (Kind::Unknown | Kind::Interface(..), _) if held.is_some() => held,
                    _ if held.as_ref().is_some_and(|v| v.shared().is_some()) => held,
                    _ if p.readonly && first.is_some() => first,
                    (Kind::Unknown | Kind::Interface(..), Some(init)) => {
                        let value =
                            self.initializer(&owner.unit, init, false, Some(object.clone()));
                        self.settle(Some(value))
                    }
                    _ => None,
                };
                out.fresh.extend(value.iter().flat_map(Arg::sources));
                if out.home == Home::Local && !p.readonly {
                    // Any method may have written it.
                    out.fresh.insert(format!("{MAYBE}{}", out.id));
                }
                out.val = match value.map(|v| v.val) {
                    Some(Val::Object(Kind::Literal(shape))) => {
                        // Methods may add or replace properties at any time.
                        shape.publish();
                        Val::Object(Kind::Literal(shape))
                    }
                    Some(v @ (Val::Object(_) | Val::Func(_))) => v,
                    Some(v) if p.readonly => v,
                    _ if !matches!(kind, Kind::Unknown) => Val::Object(kind),
                    _ => Val::Unknown,
                };
                if out.home != Home::Local {
                    self.settle_parts(&out, 0);
                }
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
}

/// A function that a call reaches through this object.
fn attached<'a>(value: Arg<'a>, object: &Arg<'a>) -> Arg<'a> {
    let Val::Func(c) = &value.val else {
        return value;
    };
    if c.bind == Bind::Fixed || c.def.call.arrow() {
        return value;
    }
    let mut next = Closure::new(c.def.clone(), c.scope.clone(), c.with(Some(object.clone())));
    next.bound.clone_from(&c.bound);
    Arg {
        val: Val::Func(Rc::new(next)),
        ..value
    }
}

pub(super) fn of_class(object: &Arg) -> bool {
    matches!(object.val, Val::Class(_) | Val::Object(Kind::Instance(..)))
}

/// The identity of an object without the calls that returned it.
pub(super) fn bare(id: &str) -> String {
    let mut parts = id.split('^');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit() || c == ':'));
    }
    out
}

/// The class as a value. Its static members are state of the module.
pub(super) fn class_value<'a>(class: &Rc<ClassRef<'a>>) -> Arg<'a> {
    Arg {
        id: format!("{}::{}", class.unit.path, class.name),
        home: Home::Module,
        ..Arg::new(Val::Class(class.clone()))
    }
}

pub(super) fn closure_of<'a>(def: Rc<Def<'a>>, this: Option<Arg<'a>>) -> Arg<'a> {
    Arg::new(Val::Func(Rc::new(Closure::new(def, None, this))))
}

pub(super) fn method<'a>(class: &Rc<ClassRef<'a>>, m: &'a MethodDefinition<'a>) -> Rc<Def<'a>> {
    Rc::new(Def {
        unit: class.unit.clone(),
        name: class.unit.key(&m.key),
        at: m.key.span().start,
        span: m.span,
        call: Callable::Function(&m.value),
        class: Some(class.clone()),
    })
}

/// A field that a class initializes with a function.
pub(super) fn field<'a>(
    class: &Rc<ClassRef<'a>>,
    p: &'a PropertyDefinition<'a>,
) -> Option<Rc<Def<'a>>> {
    let call = p.value.as_ref().and_then(callable)?;
    Some(Rc::new(Def {
        unit: class.unit.clone(),
        name: class.unit.key(&p.key),
        at: p.key.span().start,
        span: p.span,
        call,
        class: Some(class.clone()),
    }))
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

/// A member that a class declares itself. An accessor of the other direction
/// hides the whole property of the base as well.
pub(super) fn own_member<'a>(
    class: &Rc<ClassRef<'a>>,
    name: &str,
    statics: bool,
    setter: bool,
) -> Option<Member<'a>> {
    let unit = &class.unit;
    let mut declared = None;
    // The last definition counts. An accessor and a method replace each other.
    let (mut plain, mut get, mut set, mut field) = (None, None, None, None);
    for item in &class.class.body.body {
        match item {
            ClassElement::MethodDefinition(m)
                if m.r#static == statics && unit.key(&m.key) == name =>
            {
                if m.kind == MethodDefinitionKind::Constructor {
                    continue;
                }
                let found = Member::Method(method(class, m), m.kind);
                if m.value.body.is_none() {
                    let wanted = (m.kind == MethodDefinitionKind::Set) == setter;
                    if wanted || declared.is_none() {
                        declared = Some(found);
                    }
                    continue;
                }
                match m.kind {
                    MethodDefinitionKind::Get => (get, plain) = (Some(found), None),
                    MethodDefinitionKind::Set => (set, plain) = (Some(found), None),
                    _ => (plain, get, set) = (Some(found), None, None),
                }
            }
            ClassElement::PropertyDefinition(p)
                if p.r#static == statics && unit.key(&p.key) == name =>
            {
                field = Some(Member::Property(class.clone(), p));
            }
            _ => {}
        }
    }
    let accessor = match setter {
        true => set.or(get),
        false => get.or(set),
    };
    // A field belongs to the object itself and hides what the class shares.
    let found = field.or(plain).or(accessor).or(declared);
    if found.is_none() && !statics {
        let ctor = constructor(class);
        let params = ctor.map(|ctor| ctor.call.params());
        for p in params.iter().flat_map(|p| &p.items) {
            if (p.accessibility.is_some() || p.readonly)
                && p.pattern
                    .get_binding_identifier()
                    .is_some_and(|id| id.name == name)
            {
                return Some(Member::Param(class.clone(), p));
            }
        }
    }
    found
}

/// The member at this position is static.
pub(super) fn fixed(class: &ClassRef, at: u32) -> bool {
    let members = &class.class.body.body;
    let item = members
        .iter()
        .find(|i| i.span().contains_inclusive(Span::empty(at)));
    item.is_some_and(|i| i.r#static())
}
