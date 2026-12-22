//! Copies and texts of whole objects: which accessors run, and what arrives.
use super::{
    calls::Call,
    members::{of_class, Member},
    walk::Use,
    *,
};

/// Objects inside of objects that a copy or a text includes.
const MAX_SERIALIZED: usize = 32;

impl<'a> Engine<'a, '_, '_> {
    /// Reading every property of an object runs its getters.
    pub(super) fn enumerate(&mut self, call: &Call<'a>, value: &Arg<'a>, cx: &Cx) -> Result<()> {
        let Val::Object(Kind::Literal(shape)) = &value.val else {
            return Ok(());
        };
        let each = shape.names().into_iter().flat_map(|name| {
            let known = value.exact && !shape.is_loose(&name);
            let all = shape.getters(&name).into_iter();
            all.map(move |c| (c, known))
        });
        for (c, known) in each.collect::<Vec<_>>() {
            let link = call.link.clone();
            if known {
                self.accessor(&c, value, &[], link, cx)?;
            } else {
                let inner = cx.guarded("the object has this accessor");
                self.aside(&value.sources(), |e| {
                    e.accessor(&c, value, &[], link, &inner)
                })?;
            }
        }
        Ok(())
    }

    /// Copy or print a value with everything in it. Its getters run, and an
    /// object can supply something else for a text. Returns what the values
    /// from its own code depend on.
    pub(super) fn serialize(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        text: bool,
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
            Val::Object(Kind::Literal(_) | Kind::Instance(..)) if text => {
                self.member(value, "toJSON").val
            }
            _ => Val::Undefined,
        };
        if let Val::Func(c) = &own {
            let this = Some(value.clone());
            let mut given = Arg::unknown();
            let before = self.path.clone();
            let end = self.arm(&before, &sources, |e| {
                given = e.callback_on(call, c, this, &[], &inner, Use::Value)?;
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
        text: bool,
        cx: &Cx,
        around: &mut Vec<*const Shape<'a>>,
    ) -> Result<BTreeSet<String>> {
        let mut fresh = BTreeSet::new();
        let shape = match &value.val {
            Val::Object(Kind::Literal(shape) | Kind::Array(shape)) => shape.clone(),
            Val::Object(Kind::Map(shape) | Kind::Set(shape)) if !text => shape.clone(),
            Val::Object(Kind::Instance(_, _, Some(fields))) => fields.clone(),
            _ => return Ok(fresh),
        };
        if around.contains(&Rc::as_ptr(&shape)) {
            // A text cannot contain itself.
            if text {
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
        for name in shape.names().into_iter().filter(|n| !n.starts_with('#')) {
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
                fresh.extend(self.serialize(call, &given, text, cx, around)?);
            }
            if let Some(part) = shape
                .prop(&name)
                .filter(|p| p.shared().is_some() || of_class(p))
            {
                fresh.extend(self.serialize(call, &part, text, cx, around)?);
            }
        }
        around.pop();
        Ok(fresh)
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
        let from = match &source.val {
            Val::Object(Kind::Literal(from)) => Some(from.clone()),
            _ => None,
        };
        if from.as_ref().is_none_or(|from| from.is_open()) {
            // It can have any property, and every setter can run.
            self.receive_any(call, target, source, cx)?;
        }
        let Some(from) = from else { return Ok(()) };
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
            if self.sets(target, name, kind) {
                let this = Some(target.clone());
                self.enter_call(&def, None, this, &[value], link, cx, Use::Discarded)?;
                return Ok(());
            }
        }
        if let Val::Object(Kind::Literal(shape)) = &target.val {
            if shape.is_frozen() {
                self.risk();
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
