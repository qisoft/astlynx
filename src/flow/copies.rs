//! Copies and texts of whole objects: which accessors run, and what arrives.
use super::{
    calls::Call,
    members::{of_class, Member},
    walk::Use,
    *,
};

/// Objects inside of objects that a copy or a text includes.
const MAX_SERIALIZED: usize = 32;

/// The reason of a write that an object refuses.
pub(super) const FIXED: &str = "changes a property that cannot change";

/// What a call makes out of an object.
pub(super) enum Text {
    /// Another object. Nothing in the first one takes part.
    Copy,
    /// A text, which an object can supply itself.
    Whole,
    /// A text with these properties of every object.
    Only(Vec<Rc<str>>),
}
impl Text {
    fn prints(&self) -> bool {
        !matches!(self, Text::Copy)
    }
    fn keeps(&self, name: &Rc<str>) -> bool {
        match self {
            Text::Only(names) => names.contains(name),
            _ => true,
        }
    }
}

impl<'a> Engine<'a, '_, '_> {
    /// Read every property of an object, which runs its getters.
    pub(super) fn enumerate(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        shape: &Shape<'a>,
        cx: &Cx,
    ) -> Result<Vec<(Rc<str>, Arg<'a>)>> {
        let mut out = vec![];
        for name in shape.names() {
            if self.path.dead {
                break;
            }
            let found = self.own_value(call, value, (shape, &name), cx)?;
            out.push((name, found));
        }
        Ok(out)
    }

    /// Read a property that the object itself has.
    pub(super) fn own_value(
        &mut self,
        call: &Call<'a>,
        object: &Arg<'a>,
        (shape, name): (&Shape<'a>, &str),
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let getters = shape.getters(name);
        if let ([c], true) = (&getters[..], object.exact && !shape.is_loose(name)) {
            return self.accessor(c, object, &[], call.link.clone(), cx);
        }
        let mut found = shape.prop(name);
        for c in &getters {
            let link = call.link.clone();
            let inner = cx.guarded("the object has this accessor");
            let given = self.aside(&object.sources(), |e| {
                e.accessor(c, object, &[], link, &inner)
            })?;
            found = Some(match found {
                Some(found) => found.join(given),
                None => given,
            });
        }
        // A setter alone reads as undefined.
        Ok(found.unwrap_or_else(|| Arg::new(Val::Undefined)))
    }

    /// `JSON.stringify`: a list can name the properties, and a function can leave
    /// out or replace any part.
    pub(super) fn written(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        cx: &Cx,
    ) -> Result<BTreeSet<String>> {
        let around = &mut vec![];
        let Some(replacer) = call.arg(1) else {
            return self.serialize(call, value, (&Text::Whole, ""), cx, around);
        };
        let named = self.every_item(replacer).and_then(|all| {
            let all = all.into_iter().map(|name| match name.val {
                Val::Str(name) => Some(name),
                Val::Num(number) => Some(number.to_string().into()),
                _ => None,
            });
            all.collect::<Option<Vec<_>>>()
        });
        let ignored = match &replacer.val {
            Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_) | Val::Str(_) => true,
            Val::Object(Kind::Literal(_)) => replacer.exact,
            _ => false,
        };
        let text = match named {
            Some(names) => Text::Only(names),
            None if ignored => Text::Whole,
            None => {
                let mut fresh = BTreeSet::new();
                let inner = cx.guarded("the replacer keeps this part");
                self.aside(&replacer.sources(), |e| {
                    fresh = e.serialize(call, value, (&Text::Whole, ""), &inner, around)?;
                    Ok(Arg::unknown())
                })?;
                return Ok(fresh);
            }
        };
        self.serialize(call, value, (&text, ""), cx, around)
    }

    /// Copy or print a value with everything in it. Its getters run, and an
    /// object can supply something else for a text. Returns what the values
    /// from its own code depend on.
    pub(super) fn serialize(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        (text, key): (&Text, &str),
        cx: &Cx,
        around: &mut Vec<*const Shape<'a>>,
    ) -> Result<BTreeSet<String>> {
        let mut fresh = BTreeSet::new();
        if self.path.dead {
            return Ok(fresh);
        }
        self.work += 1;
        if around.len() > MAX_SERIALIZED || self.work > MAX_WORK {
            self.limited = true;
            return Ok(fresh);
        }
        let sources = value.sources();
        let certain = value.exact || !matches!(value.val, Val::Object(_));
        let inner = match certain {
            true => cx.clone(),
            false => cx.guarded("this object is the value"),
        };
        let own = match &value.val {
            Val::Object(Kind::Literal(shape)) if text.prints() && shape.has_getter("toJSON") => {
                let shape = shape.clone();
                self.own_value(call, value, (&shape, "toJSON"), &inner)?.val
            }
            Val::Object(Kind::Instance(class, ..)) if text.prints() => {
                match self.class_member(class, "toJSON", false) {
                    Some(Member::Method(def, MethodDefinitionKind::Get)) => {
                        let this = Some(value.clone());
                        let link = call.link.clone();
                        self.enter_call(&def, None, this, &[], link, &inner, Use::Value)?
                            .val
                    }
                    _ => self.member(value, "toJSON").val,
                }
            }
            Val::Object(Kind::Literal(_)) if text.prints() => self.member(value, "toJSON").val,
            _ => Val::Undefined,
        };
        if self.path.dead {
            return Ok(fresh);
        }
        if let Val::Func(c) = &own {
            let this = Some(value.clone());
            let mut given = Arg::unknown();
            let before = self.path.clone();
            let end = self.arm(&before, &sources, |e| {
                let args = [Arg::new(Val::text(key))];
                given = e.callback_on(call, c, this, &args, &inner, Use::Value)?;
                Ok(())
            })?;
            if certain && end.fails() {
                self.path.leave(Exit::Throw);
                return Ok(fresh);
            }
            fresh.extend(given.sources());
            // The result has no second chance to replace itself.
            fresh.extend(self.serialize_parts(call, &given, text, &inner, around)?);
            if certain {
                return Ok(fresh);
            }
        } else if matches!(own, Val::Any(_)) {
            self.unknown_callback(call, &Arg::new(own), &inner)?;
        }
        fresh.extend(self.serialize_parts(call, value, text, &inner, around)?);
        Ok(fresh)
    }

    fn serialize_parts(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        text: &Text,
        cx: &Cx,
        around: &mut Vec<*const Shape<'a>>,
    ) -> Result<BTreeSet<String>> {
        let mut fresh = BTreeSet::new();
        let shape = match &value.val {
            Val::Object(Kind::Literal(shape) | Kind::Array(shape)) => shape.clone(),
            Val::Object(Kind::Map(shape) | Kind::Set(shape)) if !text.prints() => shape.clone(),
            Val::Object(Kind::Instance(_, _, Some(fields))) => fields.clone(),
            _ => return Ok(fresh),
        };
        if around.contains(&Rc::as_ptr(&shape)) {
            // A text cannot contain itself.
            if text.prints() {
                self.risk();
            }
            return Ok(fresh);
        }
        around.push(Rc::as_ptr(&shape));
        let cx = match value.items().is_some() && self.every_item(value).is_none() {
            true => &cx.repeated(false),
            false => cx,
        };
        // Private fields are no properties.
        let private = matches!(value.val, Val::Object(Kind::Instance(..)));
        let hidden = |name: &Rc<str>| private && name.starts_with('#');
        let list = value.items().is_some();
        let kept = |name: &Rc<str>| !hidden(name) && (list || text.keeps(name));
        for name in shape.names().into_iter().filter(kept) {
            let getters = shape.getters(&name);
            let known = value.exact && !shape.is_loose(&name) && getters.len() == 1;
            for c in &getters {
                let link = call.link.clone();
                let given = if known {
                    self.accessor(c, value, &[], link, cx)?
                } else {
                    let inner = cx.guarded("the object has this accessor");
                    self.aside(&value.sources(), |e| {
                        e.accessor(c, value, &[], link, &inner)
                    })?
                };
                fresh.extend(given.sources());
                fresh.extend(self.serialize(call, &given, (text, &name), cx, around)?);
            }
            if let Some(part) = shape
                .prop(&name)
                .filter(|p| p.shared().is_some() || of_class(p))
            {
                fresh.extend(self.serialize(call, &part, (text, &name), cx, around)?);
            }
        }
        around.pop();
        Ok(fresh)
    }

    /// The object with the properties that a copy of it gets. A class keeps its
    /// methods, accessors and private fields.
    pub(super) fn own_fields(&mut self, value: &Arg<'a>) -> Option<(Arg<'a>, Rc<Shape<'a>>)> {
        let (class, fields) = match &value.val {
            Val::Object(Kind::Literal(shape)) => return Some((value.clone(), shape.clone())),
            Val::Object(Kind::Instance(class, false, Some(fields))) => (class, fields.clone()),
            _ => return None,
        };
        let own = self.shape();
        let mut class = Some(class.clone());
        for _ in 0..MAX_DEPTH {
            let Some(at) = class.take() else { break };
            for item in &at.class.body.body {
                let ClassElement::PropertyDefinition(p) = item else {
                    continue;
                };
                let name = at.unit.key(&p.key);
                let known = p.r#static || p.computed || fields.prop(&name).is_some();
                if !known && own.prop(&name).is_none() && members::field(&at, p).is_some() {
                    let method = self.member(value, &name);
                    self.define(&own, name.into(), method);
                }
            }
            class = match self.superclass(&at).map(|base| base.val) {
                Some(Val::Class(next)) => Some(next),
                Some(_) => {
                    own.publish();
                    None
                }
                None => None,
            };
        }
        if fields.is_open() {
            own.publish();
        }
        for (name, field) in fields.entries() {
            if fields.is_doubted(&name) {
                own.doubt(&name);
            }
            self.define(&own, name, field);
        }
        for name in own.names().iter().filter(|name| name.starts_with('#')) {
            own.forget(name);
        }
        let val = Val::Object(Kind::Literal(own.clone()));
        Some((
            Arg {
                val,
                ..value.clone()
            },
            own,
        ))
    }

    /// `Object.assign`: every property of the source is read and then written.
    pub(super) fn copy(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        source: &Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if source.nullish() == Some(true) || matches!(source.val, Val::Bool(_) | Val::Num(_)) {
            return Ok(());
        }
        let Some((own, from)) = self.own_fields(source) else {
            // It can have any property, and every setter can run.
            return self.receive_any(call, target, source, cx);
        };
        let source = &own;
        if from.parts().len() > 1 && !from.any_getter().is_empty() {
            // Each of the objects runs its own getters.
            let parts = from.parts().iter().map(|part| Arg {
                val: Val::Object(Kind::Literal(part.clone())),
                id: String::new(),
                exact: true,
                ..source.clone()
            });
            let parts: Vec<_> = parts.collect();
            self.each_part((source, &parts), "the source", cx, |e, part, cx| {
                e.copy(call, target, part, cx)?;
                Ok(Arg::new(Val::Undefined))
            })?;
            return Ok(());
        }
        if from.is_open() {
            self.receive_any(call, target, source, cx)?;
        }
        for name in from.names() {
            if self.path.dead {
                return Ok(());
            }
            let value = from.prop(&name);
            let getters = from.getters(&name);
            let one = |e: &mut Self, cx: &Cx| {
                let value = match (value, &getters[..]) {
                    (None, [c]) => e.accessor(c, source, &[], call.link.clone(), cx)?,
                    // A property with a setter only reads as undefined.
                    (None, []) => Arg::new(Val::Undefined),
                    (value, all) => {
                        let mut value = value.unwrap_or_else(Arg::unknown);
                        for c in all {
                            let link = call.link.clone();
                            value = value.join(e.accessor(c, source, &[], link, cx)?);
                        }
                        value
                    }
                };
                e.receive(call, target, &name, value.clone(), cx)?;
                Ok(value)
            };
            if source.exact && !(from.is_loose(&name) || from.is_doubted(&name)) {
                one(self, cx)?;
            } else {
                let inner = cx.guarded("the source has this property");
                self.aside(&source.sources(), |e| one(e, &inner))?;
            }
        }
        Ok(())
    }

    /// Write one copied property.
    fn receive(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        name: &Rc<str>,
        value: Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if self.path.dead {
            return Ok(());
        }
        if let Some(parts) = target.either() {
            self.each_part((target, &parts), "the target", cx, |e, part, cx| {
                e.receive(call, part, name, value.clone(), cx)?;
                Ok(Arg::new(Val::Undefined))
            })?;
            return Ok(());
        }
        let link = call.link.clone();
        let member = match &target.val {
            Val::Object(Kind::Instance(class, ..)) => self.class_member(class, name, true),
            Val::Class(class) => self.static_member(class, name, true),
            _ => None,
        };
        if let Some(Member::Method(def, kind)) = member {
            if self.blocks(target, name, kind) {
                self.emit(cx, "error", "inferred", FIXED, link);
                self.path.leave(Exit::Throw);
                return Ok(());
            }
            if self.sets(target, name, kind) {
                let this = Some(target.clone());
                self.enter_call(&def, None, this, &[value], link, cx, Use::Discarded)?;
                return Ok(());
            }
        }
        if let Val::Object(Kind::Literal(shape)) = &target.val {
            match shape.refuses(name) {
                Some(true) if target.exact => {
                    self.emit(cx, "error", "inferred", FIXED, link);
                    self.path.leave(Exit::Throw);
                    return Ok(());
                }
                Some(false) => {}
                _ => self.risk(),
            }
            let setters = shape.setters(name);
            if let ([c], true) = (&setters[..], target.exact && !shape.is_loose(name)) {
                self.accessor(c, target, &[value], link, cx)?;
                return Ok(());
            }
            for c in &setters {
                let inner = cx.guarded("the object has this accessor");
                let args = std::slice::from_ref(&value);
                self.aside(&target.sources(), |e| {
                    e.accessor(c, target, args, link.clone(), &inner)
                })?;
            }
            self.epoch += 1;
            let mut value = value.clone();
            if target.home != Home::Local {
                self.settle_in(&mut value, target, name);
            }
            shape.write(name.clone(), value, self.certain(shape, cx));
        } else if let Some(items) = target.items() {
            self.epoch += 1;
            items.publish();
            self.hold(items, &value);
        }
        self.replace_member(target, name, &value);
        self.write_field(target, Some(name), &value, cx);
        if target.home != Home::Local {
            self.release(&value, "stored_callback", cx, 0)?;
        }
        Ok(())
    }

    /// Some properties of the source are not known.
    fn receive_any(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        source: &Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let Some(parts) = target.either() {
            self.each_part((target, &parts), "the target", cx, |e, part, cx| {
                e.receive_any(call, part, source, cx)?;
                Ok(Arg::new(Val::Undefined))
            })?;
            return Ok(());
        }
        if let Val::Object(Kind::Literal(shape)) = &target.val {
            let inner = cx.guarded("the source has this property");
            for c in shape.any_setter() {
                self.aside(&source.sources(), |e| {
                    let link = call.link.clone();
                    e.accessor(&c, target, &[Arg::unknown()], link, &inner)
                })?;
            }
        }
        let (class, statics) = match &target.val {
            Val::Object(Kind::Instance(class, ..)) => (Some(class.clone()), false),
            Val::Class(class) => (Some(class.clone()), true),
            _ => (None, false),
        };
        for def in class.map_or_else(Vec::new, |class| self.class_setters(class, statics)) {
            let inner = cx.guarded("the source has this property");
            self.aside(&source.sources(), |e| {
                let this = Some(target.clone());
                let link = call.link.clone();
                let given = [Arg::unknown()];
                e.enter_call(&def, None, this, &given, link, &inner, Use::Discarded)
            })?;
        }
        if let Some(state) = target.state() {
            self.epoch += 1;
            state.blur();
            state.mix(source.sources());
        }
        Ok(())
    }
}
