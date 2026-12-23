//! Reads and writes of names and members.
use super::{members::Member, resolve::Found, walk::Use, *};

/// An evaluated assignment target.
pub(super) enum Place<'a> {
    Name(&'a IdentifierReference<'a>),
    Member(&'a MemberExpression<'a>, Arg<'a>, Option<String>),
    Nothing,
}

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn identifier(
        &mut self,
        f: &Rc<Frame<'a>>,
        id: &'a IdentifierReference<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let Some(symbol) = f.unit.symbol(id) else {
            if id.name == "undefined" {
                return Ok(Arg::new(Val::Undefined));
            }
            return Ok(Arg::object(
                Kind::Unknown,
                id.name.to_string(),
                Home::Global,
            ));
        };
        if let Some((frame, arg)) = f.find(symbol) {
            if self.here.era > 0 && !Rc::ptr_eq(&frame, f) && f.unit.mutated(symbol) {
                // The function around may have written it in the meantime.
                let home = arg.home;
                let id = id.name.to_string();
                return Ok(self.filled_up(arg.join(Arg::stored(id, home))));
            }
            return Ok(self.filled_up(arg));
        }
        let value = self.symbol(&f.unit.clone(), symbol)?;
        let value = self.filled_up(value);
        if state(&value) {
            let known = self.imported_symbol(&f.unit, symbol);
            let source = known.unwrap_or_else(|| (f.unit.clone(), symbol));
            self.input(f, source, &value, id.span, cx);
        }
        Ok(value)
    }

    fn input(
        &mut self,
        f: &Rc<Frame<'a>>,
        (unit, symbol): (Rc<Unit<'a>>, SymbolId),
        value: &Arg<'a>,
        span: Span,
        cx: &Cx,
    ) {
        let name = unit.sem.scoping().symbol_name(symbol).to_owned();
        let link = self.link(&f.unit, span);
        self.read(
            cx,
            Input {
                id: value.id.clone(),
                name,
                home: value.home,
                site: link,
                source: Source::Symbol(unit, symbol),
            },
        );
    }

    pub(super) fn read(&mut self, cx: &Cx, input: Input<'a>) {
        if self.path.dead {
            return;
        }
        let (home, id, link) = (input.home, input.id.clone(), input.site.clone());
        self.influence(&input);
        if let Some(step) = self.emit(cx, "read", "proven", "nonlocal read", link) {
            step.scope = Some(home);
            step.data.insert("resource".into(), json!(id));
        }
    }

    /// Every input is listed once. More of them than fit stay unknown.
    pub(super) fn influence(&mut self, input: &Input<'a>) {
        if self.inputs.iter().any(|i| i.id == input.id) {
            return;
        }
        match self.inputs.len() < MAX_INPUTS {
            true => self.inputs.push(input.clone()),
            false => self.limited = true,
        }
    }

    pub(super) fn member_expr(
        &mut self,
        f: &Rc<Frame<'a>>,
        m: &'a MemberExpression<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if let Expression::Super(_) = m.object() {
            return match member_name(m) {
                Some(name) => self.super_member(f, &name, m.span(), cx),
                None => Ok(Arg::unknown()),
            };
        }
        // An absent object of an optional link ends the whole chain, and
        // neither a key nor a getter behind it runs.
        if let Some(gate) = calls::before(m).filter(|g| self.gated(f, g.span()).is_none()) {
            let target = self.chain(f, gate, cx)?;
            return self.behind(f, gate, target, cx, |e, cx| e.member_expr(f, m, cx));
        }
        let object = self.expr(f, m.object(), cx)?;
        let object = &object;
        if let MemberExpression::ComputedMemberExpression(c) = m {
            let key = self.expr(f, &c.expression, cx)?;
            if let Val::Str(name) = &key.val {
                return self.get(f, object, name, m.span(), cx);
            }
            if self.absent(f, object, m.span(), cx) {
                return Ok(Arg::unknown());
            }
            if environment(object) {
                let text = compact(f.unit.slice(c.expression.span()), 40);
                self.surroundings(f, format!("{}[{text}]", object.id), m.span(), cx);
            }
            let mut out = match &object.val {
                Val::Object(Kind::Literal(shape)) => self.choices(object, shape),
                _ => self.element(object, Some(&key)),
            };
            out.fresh.extend(key.sources());
            if let Val::Object(Kind::Literal(shape)) = &object.val {
                // Any of its accessors may be the one.
                for c in shape.any_getter() {
                    let link = self.link(&f.unit, m.span());
                    let inner = cx.guarded("the key selects an accessor");
                    self.aside(&key.sources(), |e| {
                        e.accessor(&c, object, &[], link, &inner)
                    })?;
                }
            }
            return Ok(out);
        }
        let name = member_name(m).unwrap_or_default();
        self.get(f, object, &name, m.span(), cx)
    }

    /// Run a getter or setter. A throw in it is a throw of the access.
    pub(super) fn accessor(
        &mut self,
        c: &Rc<Closure<'a>>,
        object: &Arg<'a>,
        args: &[Arg<'a>],
        link: Link,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let this = Some(object.clone());
        self.enter_call(&c.def, c.scope.clone(), this, args, link, cx, Use::Value)
    }

    /// Null and undefined have no properties. Any access throws.
    pub(super) fn absent(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        span: Span,
        cx: &Cx,
    ) -> bool {
        let absent = object.nullish() == Some(true);
        if absent {
            let link = self.link(&f.unit, span);
            let reason = "uses a property of an absent value";
            self.emit(cx, "error", "inferred", reason, link);
            self.path.leave(Exit::Throw);
        } else if object.doubtful() {
            self.risk();
        }
        absent
    }

    /// Read a property, through its accessor if it has one.
    pub(super) fn get(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        name: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if self.absent(f, object, span, cx) {
            return Ok(Arg::unknown());
        }
        if let Some(parts) = object.either() {
            let text = compact(f.unit.slice(span), 60);
            return self.each_part((object, &parts), &text, cx, |e, part, cx| {
                e.get(f, part, name, span, cx)
            });
        }
        self.receiver_read(f, object, name, span, cx);
        self.limited |= object.shared().is_some_and(|shape| shape.is_cut());
        match &object.val {
            Val::Object(Kind::Instance(class, ..)) => {
                if let Some(Member::Method(def, MethodDefinitionKind::Get)) =
                    self.class_member(class, name, false)
                {
                    return self.property(f, object, def, None, span, cx);
                }
            }
            Val::Object(Kind::Literal(shape)) => {
                let getters = shape.getters(name);
                if let ([c], true) = (&getters[..], object.exact && !shape.is_loose(name)) {
                    let link = self.link(&f.unit, span);
                    return self.accessor(c, object, &[], link, cx);
                }
                if !getters.is_empty() {
                    // One of several objects, and not each has the accessor.
                    let mut out = self.member(object, name);
                    for c in &getters {
                        let link = self.link(&f.unit, span);
                        let inner = cx.guarded("the object has this accessor");
                        let value = self.aside(&object.sources(), |e| {
                            e.accessor(c, object, &[], link, &inner)
                        })?;
                        out = out.join(value);
                    }
                    return Ok(out);
                }
            }
            Val::Class(class) => {
                if let Some(Member::Method(def, MethodDefinitionKind::Get)) =
                    self.static_member(class, name, false)
                {
                    let link = self.link(&f.unit, span);
                    let this = Some(object.clone());
                    return self.enter_call(&def, None, this, &[], link, cx, Use::Value);
                }
            }
            Val::Object(Kind::Interface(..)) => {
                if let Some(given) = self.declared_property(f, object, name, None, span, cx)? {
                    let mut value = self.member(object, name);
                    if matches!(value.val, Val::Unknown) {
                        return Ok(value.join(given));
                    }
                    // The declared type tells more than one of its classes.
                    value.fresh.extend(given.sources());
                    return Ok(value);
                }
            }
            Val::Object(Kind::Namespace(path)) => {
                let found = self.exported(path, name, 0)?;
                if let Some(Found::Symbol(unit, symbol)) = found {
                    let value = self.symbol(&unit, symbol)?;
                    if state(&value) {
                        self.input(f, (unit, symbol), &value, span, cx);
                    }
                    return Ok(value);
                }
            }
            _ => {}
        }
        let value = self.member(object, name);
        Ok(self.filled_up(value))
    }

    /// A buffer depends on what a call has written into it.
    fn filled_up(&self, mut value: Arg<'a>) -> Arg<'a> {
        if let Some(sources) = self.poured.get(&value.id).filter(|_| !value.id.is_empty()) {
            value.fresh.extend(sources.iter().cloned());
        }
        value
    }

    pub(super) fn receiver_read(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        name: &str,
        span: Span,
        cx: &Cx,
    ) {
        let id = object.part(&format!(".{name}")).id;
        if matches!(id.as_str(), "process.env" | "import.meta.env") {
            return;
        }
        let page = ["window", "document", "navigator", "location", "screen"];
        let page = object.home == Home::Global && page.contains(&object.id.as_str());
        if page || environment(object) {
            return self.surroundings(f, id, span, cx);
        }
        if let Val::Class(class) = &object.val {
            let member = self.static_member(class, name, false);
            let Some(Member::Property(owner, p)) = member else {
                return;
            };
            if p.readonly && p.value.as_ref().is_some_and(|v| v.is_literal()) {
                return;
            }
            let site = self.link(&f.unit, span);
            self.read(
                cx,
                Input {
                    name: format!("{}.{name}", owner.name),
                    id: format!("{}::{}.{name}", owner.unit.path, owner.name),
                    home: Home::Module,
                    site,
                    source: Source::Member(owner, name.into(), true),
                },
            );
            return;
        }
        let Val::Object(Kind::Instance(class, ..)) = &object.val else {
            return;
        };
        if object.home == Home::Local
            || summary::nested(&object.id)
            || matches!(
                self.class_member(class, name, false),
                Some(Member::Method(..))
            )
        {
            return;
        }
        let site = self.link(&f.unit, span);
        self.read(
            cx,
            Input {
                name: id.clone(),
                id,
                home: object.home,
                site,
                source: Source::Member(class.clone(), name.into(), false),
            },
        );
    }

    /// A value of the platform that differs between processes.
    fn surroundings(&mut self, f: &Rc<Frame<'a>>, id: String, span: Span, cx: &Cx) {
        let site = self.link(&f.unit, span);
        let input = Input {
            name: id.clone(),
            id,
            home: Home::Global,
            site,
            source: Source::Environment,
        };
        self.read(cx, input);
    }

    /// `delete object.name`. The property itself is not read.
    pub(super) fn unset(
        &mut self,
        f: &Rc<Frame<'a>>,
        m: &'a MemberExpression<'a>,
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if let Some(gate) = calls::before(m).filter(|g| self.gated(f, g.span()).is_none()) {
            let target = self.chain(f, gate, cx)?;
            if !self.path.dead && target.value.nullish() == Some(true) {
                // There is nothing to delete.
                return Ok(Arg::new(Val::Bool(true)));
            }
            return self.behind(f, gate, target, cx, |e, cx| e.unset(f, m, span, cx));
        }
        let object = self.expr(f, m.object(), cx)?;
        let mut name = member_name(m);
        if let MemberExpression::ComputedMemberExpression(c) = m {
            if let Val::Str(key) = self.expr(f, &c.expression, cx)?.val {
                name = Some(key.to_string());
            }
        }
        if self.absent(f, &object, m.span(), cx) {
            return Ok(Arg::unknown());
        }
        if let Some(shape) = object.shared().filter(|shape| shape.is_locked()) {
            let known = name.as_ref().filter(|_| object.exact);
            if known.is_some_and(|name| shape.keeps(name)) {
                self.refused(f, span, cx);
                return Ok(Arg::new(Val::Bool(false)));
            }
            self.risk();
        }
        let kind = "mutation.delete";
        self.mutation(f, cx, kind, span, m.span(), &object, name.clone());
        let shape = match &object.val {
            Val::Object(Kind::Literal(shape)) => Some(shape),
            _ => object.items(),
        };
        if let Some(parts) = object.either() {
            let inner = cx.guarded("this object is the target");
            for part in parts.iter() {
                self.unset_field(part, name.as_deref(), &inner);
            }
        } else {
            self.unset_field(&object, name.as_deref(), cx);
        }
        if let Some(shape) = shape {
            self.epoch += 1;
            match name.filter(|_| object.items().is_none()) {
                Some(name) => shape.remove(&name, self.certain(shape, cx)),
                None => shape.blur(),
            }
        }
        Ok(Arg::unknown())
    }

    /// Evaluate the target of an assignment without writing it.
    pub(super) fn place(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a SimpleAssignmentTarget<'a>,
        cx: &Cx,
    ) -> Result<Place<'a>> {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = target {
            return Ok(Place::Name(id));
        }
        let member = target.as_member_expression().or_else(|| {
            target
                .get_expression()
                .and_then(|e| e.get_inner_expression().as_member_expression())
        });
        let Some(m) = member else {
            // A type assertion around a name.
            return Ok(
                match target.get_expression().map(|e| e.get_inner_expression()) {
                    Some(Expression::Identifier(id)) => Place::Name(id),
                    _ => Place::Nothing,
                },
            );
        };
        let object = self.expr(f, m.object(), cx)?;
        let mut name = member_name(m);
        if let MemberExpression::ComputedMemberExpression(c) = m {
            if let Val::Str(key) = self.expr(f, &c.expression, cx)?.val {
                name = Some(key.to_string());
            }
        }
        Ok(Place::Member(m, object, name))
    }

    /// The read of a compound assignment or an update.
    pub(super) fn read_place(
        &mut self,
        f: &Rc<Frame<'a>>,
        place: &Place<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        match place {
            Place::Name(id) => self.identifier(f, id, cx),
            Place::Member(m, object, Some(name)) => self.get(f, object, name, m.span(), cx),
            _ => Ok(Arg::unknown()),
        }
    }

    pub(super) fn assign(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a AssignmentTarget<'a>,
        value: Arg<'a>,
        kind: &str,
        cx: &Cx,
    ) -> Result<()> {
        if let Some(t) = target.as_simple_assignment_target() {
            return self.write_target(f, t, value, kind, target.span(), cx);
        }
        match target {
            AssignmentTarget::ArrayAssignmentTarget(t) => {
                if self.absent(f, &value, t.span, cx) {
                    return Ok(());
                }
                for (i, item) in t.elements.iter().enumerate() {
                    let Some(item) = item else { continue };
                    let part = self.element_at(&value, i);
                    self.assign_default(f, item, part, kind, cx)?;
                }
                if let Some(rest) = &t.rest {
                    let at = format!("{}::rest", self.link(&f.unit, rest.span).at());
                    let tail = self.tail(&value, t.elements.len(), at);
                    self.assign(f, &rest.target, tail, kind, cx)?;
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(t) => {
                if self.absent(f, &value, t.span, cx) {
                    return Ok(());
                }
                let mut taken = vec![];
                for item in &t.properties {
                    match item {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            taken.push(Some(p.binding.name.to_string()));
                            let mut part = self.get(f, &value, &p.binding.name, p.span, cx)?;
                            if let Some(e) = &p.init {
                                part = self.or_default(f, part, e, &p.binding.name, cx)?;
                            }
                            self.write_name(f, &p.binding, part, kind, p.span, cx)?;
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            if p.computed {
                                self.expr(f, p.name.to_expression(), cx)?;
                            }
                            let key = f.unit.key(&p.name);
                            taken.push((!p.computed).then(|| key.clone()));
                            let part = self.get(f, &value, &key, p.span, cx)?;
                            self.assign_default(f, &p.binding, part, kind, cx)?;
                        }
                    }
                }
                if let Some(rest) = &t.rest {
                    let other = self.rest(f, &value, &taken, rest.span, cx)?;
                    self.assign(f, &rest.target, other, kind, cx)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A default runs only for an absent value.
    pub(super) fn or_default(
        &mut self,
        f: &Rc<Frame<'a>>,
        value: Arg<'a>,
        other: &'a Expression<'a>,
        name: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        match value.missing() {
            Some(false) => Ok(value),
            Some(true) => self.expr(f, other, cx),
            None => {
                let guard = Guard::text(format!("{name} === undefined"));
                let fresh = value.sources();
                let mut other = self.maybe(f, other, cx, guard, &fresh, Use::Value)?;
                other.fresh.extend(fresh);
                // Keep the identity of the value for reports.
                let id = (value.id.clone(), value.home);
                let mut both = value.join(other);
                if !id.0.is_empty() && matches!(both.val, Val::Unknown) {
                    (both.id, both.home) = id;
                }
                Ok(both)
            }
        }
    }

    fn assign_default(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a AssignmentTargetMaybeDefault<'a>,
        value: Arg<'a>,
        kind: &str,
        cx: &Cx,
    ) -> Result<()> {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(t) => {
                let name = compact(f.unit.slice(t.binding.span()), 60);
                let value = self.or_default(f, value, &t.init, &name, cx)?;
                self.assign(f, &t.binding, value, kind, cx)
            }
            _ => self.assign(f, target.to_assignment_target(), value, kind, cx),
        }
    }

    fn write_target(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a SimpleAssignmentTarget<'a>,
        value: Arg<'a>,
        kind: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        let place = self.place(f, target, cx)?;
        self.store(f, place, value, kind, span, cx)
    }

    pub(super) fn store(
        &mut self,
        f: &Rc<Frame<'a>>,
        place: Place<'a>,
        value: Arg<'a>,
        kind: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        let mut value = value;
        value.fresh.extend(self.path.written());
        let (m, object, name) = match place {
            Place::Name(id) => {
                return self.write_name(f, id, value, kind, span, cx);
            }
            Place::Member(m, object, name) => (m, object, name),
            Place::Nothing => return Ok(()),
        };
        if self.absent(f, &object, m.span(), cx) {
            return Ok(());
        }
        if let Some(parts) = object.either() {
            let text = compact(f.unit.slice(m.span()), 60);
            self.each_part((&object, &parts), &text, cx, |e, part, cx| {
                let place = Place::Member(m, part.clone(), name.clone());
                e.store(f, place, value.clone(), kind, span, cx)?;
                Ok(Arg::new(Val::Undefined))
            })?;
            return Ok(());
        }
        if let Some(shape) = object.shared().filter(|shape| shape.is_locked()) {
            let refuses = match (&name, object.items()) {
                (Some(name), None) => shape.refuses(name) == Some(true),
                // An array has a length besides its items.
                _ => shape.is_frozen() && shape.any_setter().is_empty(),
            };
            if object.exact && refuses {
                self.refused(f, span, cx);
                return Ok(());
            }
            self.risk();
        }
        if let Some(name) = &name {
            let given = Some(value.clone());
            self.declared_property(f, &object, name, given, span, cx)?;
        }
        if let Some(items) = object.items() {
            items.publish();
            self.hold(items, &value);
            self.epoch += 1;
        }
        if let Val::Object(Kind::Literal(shape)) = &object.val {
            self.limited |= shape.is_cut();
            let setters = match &name {
                Some(name) => shape.setters(name),
                // The key may name any of them.
                None => shape.any_setter(),
            };
            let fixed = |name: &String| object.exact && !shape.is_loose(name);
            let certain = name.as_ref().is_some_and(fixed);
            if let ([c], true) = (&setters[..], certain) {
                let link = self.link(&f.unit, span);
                self.accessor(c, &object, &[value], link, cx)?;
                return Ok(());
            }
            if certain && name.as_ref().is_some_and(|n| shape.has_getter(n)) && setters.is_empty() {
                self.refused(f, span, cx);
                return Ok(());
            }
            if setters.is_empty() && name.as_ref().is_none_or(|n| shape.has_getter(n)) {
                // Modules are strict. There a write without a setter throws.
                self.risk();
            }
            for c in &setters {
                let link = self.link(&f.unit, span);
                let inner = cx.guarded("the object has this accessor");
                let args = std::slice::from_ref(&value);
                self.aside(&object.sources(), |e| {
                    e.accessor(c, &object, args, link, &inner)
                })?;
            }
            self.epoch += 1;
            if object.home != Home::Local {
                self.settle_in(&mut value, &object, name.as_deref().unwrap_or("[]"));
            }
            match &name {
                None => {
                    shape.blur();
                    shape.mix(value.sources());
                }
                Some(name) => {
                    let certain = self.certain(shape, cx);
                    shape.write(name.as_str().into(), value.clone(), certain)
                }
            }
        }
        if let (Val::Class(class), Some(name)) = (&object.val, &name) {
            if let Some(Member::Method(def, kind)) = self.static_member(class, name, true) {
                if self.blocks(&object, name, kind) {
                    self.refused(f, span, cx);
                    return Ok(());
                }
                if self.sets(&object, name, kind) {
                    self.property(f, &object, def, Some(value), span, cx)?;
                    return Ok(());
                }
            }
        }
        if let (Val::Object(Kind::Instance(class, ..)), Some(name)) = (&object.val, &name) {
            if let Some(Member::Method(def, kind)) = self.class_member(class, name, true) {
                if self.blocks(&object, name, kind) {
                    self.refused(f, span, cx);
                    return Ok(());
                }
                if self.sets(&object, name, kind) {
                    self.property(f, &object, def, Some(value), span, cx)?;
                    return Ok(());
                }
            }
        }
        if let Some(name) = &name {
            self.replace_member(&object, name, &value);
        }
        self.write_field(&object, name.as_deref(), &value, cx);
        // A callback stored on a surviving object runs later.
        if object.home != Home::Local {
            self.release(&value, "stored_callback", cx, 0)?;
        }
        self.mutation(f, cx, kind, span, m.span(), &object, name);
        Ok(())
    }

    /// The object does not take the change. Only strict code throws then.
    fn refused(&mut self, f: &Rc<Frame<'a>>, span: Span, cx: &Cx) {
        if f.unit.strict(span) {
            let link = self.link(&f.unit, span);
            self.emit(cx, "error", "inferred", copies::FIXED, link);
            self.path.leave(Exit::Throw);
        } else {
            self.risk();
        }
    }

    /// The class only has a getter for the name, and nothing can hide it.
    pub(super) fn blocks(&self, object: &Arg<'a>, name: &str, kind: MethodDefinitionKind) -> bool {
        let known = match &object.val {
            Val::Object(Kind::Instance(_, open, fields)) => {
                let own = fields
                    .as_ref()
                    .is_some_and(|fields| fields.is_open() || fields.prop(name).is_some());
                object.exact && !open && !own
            }
            _ => object.exact,
        };
        let id = members::bare(&object.id);
        kind == MethodDefinitionKind::Get
            && known
            && !self.replaced.contains_key(&(id, name.to_owned()))
    }

    /// A write runs the setter. An accessor without one lets it throw.
    pub(super) fn sets(
        &mut self,
        object: &Arg<'a>,
        name: &str,
        kind: MethodDefinitionKind,
    ) -> bool {
        let id = members::bare(&object.id);
        let replaced = self.replaced.contains_key(&(id, name.to_owned()));
        if kind == MethodDefinitionKind::Get && !replaced {
            self.risk();
        }
        kind == MethodDefinitionKind::Set
    }

    fn write_name(
        &mut self,
        f: &Rc<Frame<'a>>,
        id: &IdentifierReference<'a>,
        value: Arg<'a>,
        kind: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        let mut value = value;
        value.fresh.extend(self.path.written());
        let given = value.clone();
        let home = match f.unit.symbol(id) {
            None => Home::Global,
            Some(symbol) => {
                if let Some((frame, old)) = f.find(symbol) {
                    let mut next = value;
                    let plain = Rc::ptr_eq(&frame, f) && cx.sure && !cx.many;
                    if !plain {
                        next = old.join(next);
                    }
                    if !plain || !f.unit.settled(symbol) {
                        next.exact = false;
                        if !matches!(next.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
                            next.val = Val::Unknown;
                        }
                    }
                    frame.set(symbol, next);
                    if f.unit.captured(symbol) {
                        self.epoch += 1;
                    }
                    if frame.active.get() && matches!(cx.timing, None | Some("iteration")) {
                        Home::Local
                    } else {
                        Home::Captured
                    }
                } else {
                    let known = self.symbol(&f.unit.clone(), symbol)?;
                    let key = (f.unit.path.clone(), symbol);
                    self.globals.insert(key, known.join(value));
                    self.epoch += 1;
                    match f.unit.is_module(symbol) {
                        true => Home::Module,
                        false => Home::Captured,
                    }
                }
            }
        };
        let link = self.link(&f.unit, span);
        let resource = match home {
            Home::Module => format!("{}::{}", f.unit.path, id.name),
            _ => id.name.to_string(),
        };
        let resource = Arg::stored(resource, home).id;
        if let Some(step) = self.emit(cx, kind, "proven", "write in source", link) {
            step.scope = Some(home);
            step.data.insert("target".into(), json!(id.name.as_str()));
            step.data.insert("resource".into(), json!(resource));
        }
        // A callback that outlives the call runs later.
        if home != Home::Local {
            self.release(&given, "stored_callback", cx, 0)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn mutation(
        &mut self,
        f: &Rc<Frame<'a>>,
        cx: &Cx,
        kind: &str,
        span: Span,
        target: Span,
        object: &Arg<'a>,
        name: Option<String>,
    ) {
        let link = self.link(&f.unit, span);
        let resource = match name {
            Some(name) => object.part(&format!(".{name}")).id,
            _ => object.id.clone(),
        };
        let evidence = if kind.starts_with("mutation.") && object.home != Home::Unknown {
            "proven"
        } else {
            "inferred"
        };
        let text = compact(f.unit.slice(target), 80);
        if let Some(step) = self.emit(cx, kind, evidence, "write in source", link) {
            step.scope = Some(object.home);
            step.data.insert("target".into(), json!(text));
            if !resource.is_empty() {
                step.data.insert("resource".into(), json!(resource));
            }
            if !object.exact {
                step.data.insert("alias".into(), json!(true));
            }
        }
    }

    /// Name and offset of the variable or property that holds a function.
    pub(super) fn binding_name(&self, unit: &Unit<'a>, span: Span) -> Option<(String, u32)> {
        let node = unit.shape(span)?;
        match unwrap_parent(unit, node).1 {
            AstKind::VariableDeclarator(v) => {
                v.id.get_binding_identifier()
                    .map(|id| (id.name.to_string(), id.span.start))
            }
            AstKind::PropertyDefinition(p) => Some((unit.key(&p.key), p.key.span().start)),
            _ => None,
        }
    }
}

/// Settings of the process that runs the code.
fn environment(object: &Arg) -> bool {
    object.home == Home::Global && matches!(object.id.as_str(), "process.env" | "import.meta.env")
}

/// The value belongs to the module or to a function around. Functions,
/// classes and imports are code. The state of a shared instance is read
/// through its members.
fn state(value: &Arg) -> bool {
    let code = match &value.val {
        Val::Func(_) | Val::Class(_) => true,
        Val::Object(Kind::External(..) | Kind::Namespace(_)) => true,
        Val::Object(Kind::Instance(..)) => value.exact,
        Val::Object(Kind::Literal(shape)) => {
            let props = shape.entries();
            value.exact
                && !shape.is_open()
                && !props.is_empty()
                && props.iter().all(|(_, p)| matches!(p.val, Val::Func(_)))
        }
        _ => false,
    };
    matches!(value.home, Home::Module | Home::Captured) && !code
}

pub(super) fn member_name(m: &MemberExpression) -> Option<String> {
    match m {
        MemberExpression::StaticMemberExpression(s) => Some(s.property.name.to_string()),
        MemberExpression::PrivateFieldExpression(p) => Some(format!("#{}", p.field.name)),
        MemberExpression::ComputedMemberExpression(c) => match &c.expression {
            Expression::StringLiteral(s) => Some(s.value.to_string()),
            _ => None,
        },
    }
}
