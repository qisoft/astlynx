//! Built-ins that write properties of an object: `Object.assign` and the
//! functions of `Reflect`.
use super::{calls::Call, locks::FIXED, members::Member, walk::Use, *};

/// An object that a built-in writes.
struct Target<'c, 'a> {
    call: &'c Call<'a>,
    object: Arg<'a>,
    /// Whether something has arrived there, and if that is certain.
    wrote: Cell<Option<bool>>,
}
impl<'c, 'a> Target<'c, 'a> {
    fn new(call: &'c Call<'a>, object: Arg<'a>) -> Self {
        let wrote = Cell::new(None);
        Self {
            call,
            object,
            wrote,
        }
    }
}

impl<'a> Engine<'a, '_, '_> {
    /// The model of a built-in that writes its first argument.
    pub(super) fn assigns(&mut self, call: &Call<'a>, path: &str, cx: &Cx) -> Result<Arg<'a>> {
        let none = || Arg::new(Val::Undefined);
        let object = call.arg(0).cloned().unwrap_or_else(none);
        let reflects = path.starts_with("Reflect.");
        let plain = matches!(object.val, Val::Bool(_) | Val::Num(_) | Val::Str(_));
        if object.nullish() == Some(true) || reflects && plain {
            // It fails before it reads any source.
            let link = call.link.clone();
            let reason = "writes to an absent value";
            self.emit(cx, "error", "inferred", reason, link);
            self.path.leave(Exit::Throw);
            return Ok(Arg::unknown());
        }
        if object.doubtful() {
            self.risk();
        }
        let target = Target::new(call, object);
        let key = call.arg(1).and_then(|key| match &key.val {
            Val::Str(name) => Some(name.clone()),
            Val::Num(at) => Some(at.to_string().into()),
            _ => None,
        });
        match (path, key) {
            ("Object.assign", _) => {
                for source in call.args.iter().skip(1) {
                    self.copy(&target, source, cx)?;
                }
                return Ok(target.object);
            }
            ("Reflect.set", Some(name)) if call.args.len() == 3 => {
                return self.reflected(&target, &name, call.arg(2), cx);
            }
            ("Reflect.deleteProperty", Some(name)) => {
                return self.reflected(&target, &name, None, cx);
            }
            _ => {}
        }
        if let Some(shape) = target.object.state().cloned() {
            if !reflects && shape.may_be(Lock::Fixed) {
                self.risk();
            }
            self.epoch += 1;
            shape.blur();
            let sources = call.args.iter().skip(1).flat_map(Arg::sources);
            shape.mix(sources.collect::<Vec<_>>());
        }
        // A new accessor runs with any later use of the object.
        for a in call.args.iter().skip(1) {
            self.release(a, "callback", cx, 0)?;
        }
        self.wrote(&target, cx);
        Ok(match reflects {
            // It tells whether the object has taken the change.
            true => call.plain(),
            false => target.object,
        })
    }

    /// `Reflect.set` with a value, or `Reflect.deleteProperty`. A refusal is no
    /// failure here.
    fn reflected(
        &mut self,
        target: &Target<'_, 'a>,
        name: &Rc<str>,
        value: Option<&Arg<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let object = &target.object;
        if let Some(parts) = object.either() {
            return self.each_part((object, &parts), "the target", cx, |e, part, cx| {
                e.reflected(&Target::new(target.call, part.clone()), name, value, cx)
            });
        }
        let refused = match value {
            Some(_) => self.refuses(object, Some(name)),
            None => self.keeps(object, Some(name)),
        };
        if refused == Some(true) {
            return Ok(Arg::new(Val::Bool(false)));
        }
        let known = matches!(
            object.val,
            Val::Object(Kind::Literal(_) | Kind::Instance(_, false, _))
        );
        let write = |e: &mut Self, cx: &Cx| {
            match value {
                Some(value) => e.receive(target, name, value.clone(), cx)?,
                None => {
                    e.epoch += 1;
                    e.unset_field(object, Some(name), cx);
                    match (&object.val, object.shared()) {
                        (Val::Object(Kind::Literal(_)), Some(shape)) => {
                            shape.remove(name, e.certain(shape, cx));
                        }
                        (_, Some(shape)) => shape.blur(),
                        _ => {}
                    }
                    e.wrote(target, cx);
                }
            }
            Ok(Arg::new(Val::Bool(true)))
        };
        if known && object.exact && refused.is_some() {
            return write(self, cx);
        }
        let inner = cx.guarded("the object takes the change");
        self.aside(&object.sources(), |e| write(e, &inner))?;
        Ok(target.call.plain())
    }

    /// The object has changed. One write stands for all that follow.
    fn wrote(&mut self, target: &Target<'_, 'a>, cx: &Cx) {
        let sure = self.sure(cx);
        if target.wrote.get().is_some_and(|known| known || !sure) {
            return;
        }
        target.wrote.set(Some(sure));
        let link = target.call.link.clone();
        let reason = "writes its first argument";
        if let Some(step) = self.emit(cx, "mutation.assign", "proven", reason, link) {
            step.scope = Some(target.object.home);
            step.data.insert("target".into(), json!(target.object.id));
            if !target.object.id.is_empty() {
                step.data.insert("resource".into(), json!(target.object.id));
            }
        }
    }

    /// `Object.assign`: every property of the source is read and then written.
    fn copy(&mut self, target: &Target<'_, 'a>, source: &Arg<'a>, cx: &Cx) -> Result<()> {
        if self.path.dead
            || source.nullish() == Some(true)
            || matches!(source.val, Val::Bool(_) | Val::Num(_))
        {
            return Ok(());
        }
        let link = || target.call.link.clone();
        let Some((own, from)) = self.own_fields(source) else {
            // It can have any property, and every setter can run.
            return self.receive_any(target, source, cx);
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
                e.copy(target, part, cx)?;
                Ok(Arg::new(Val::Undefined))
            })?;
            return Ok(());
        }
        if from.is_open() {
            self.receive_any(target, source, cx)?;
        }
        for name in from.names() {
            if self.path.dead {
                return Ok(());
            }
            let value = from.prop(&name);
            let getters = from.getters(&name);
            let one = |e: &mut Self, cx: &Cx| {
                let value = match (value, &getters[..]) {
                    (None, [c]) => e.accessor(c, source, &[], link(), cx)?,
                    // A property with a setter only reads as undefined.
                    (None, []) => Arg::new(Val::Undefined),
                    (value, all) => {
                        let mut value = value.unwrap_or_else(Arg::unknown);
                        for c in all {
                            value = value.join(e.accessor(c, source, &[], link(), cx)?);
                        }
                        value
                    }
                };
                e.receive(target, &name, value.clone(), cx)?;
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

    /// The same for each of the objects that the target may be.
    fn each_target(
        &mut self,
        target: &Target<'_, 'a>,
        cx: &Cx,
        mut run: impl FnMut(&mut Self, &Target<'_, 'a>, &Cx) -> Result<()>,
    ) -> Result<bool> {
        let object = &target.object;
        let Some(parts) = object.either() else {
            return Ok(false);
        };
        self.each_part((object, &parts), "the target", cx, |e, part, cx| {
            run(e, &Target::new(target.call, part.clone()), cx)?;
            Ok(Arg::new(Val::Undefined))
        })?;
        Ok(true)
    }

    /// Write one copied property.
    fn receive(
        &mut self,
        target: &Target<'_, 'a>,
        name: &Rc<str>,
        value: Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let one =
            |e: &mut Self, part: &Target<'_, 'a>, cx: &Cx| e.receive(part, name, value.clone(), cx);
        if self.path.dead || self.each_target(target, cx, one)? {
            return Ok(());
        }
        let object = &target.object;
        let link = target.call.link.clone();
        match self.refuses(object, Some(name)) {
            Some(true) => {
                self.emit(cx, "error", "inferred", FIXED, link);
                self.path.leave(Exit::Throw);
                return Ok(());
            }
            Some(false) => {}
            None => self.risk(),
        }
        let member = match &object.val {
            Val::Object(Kind::Instance(class, ..)) => self.class_member(class, name, true),
            Val::Class(class) => self.static_member(class, name, true),
            _ => None,
        };
        if let Some(Member::Method(def, kind)) = member {
            if self.sets(object, name, kind) {
                let this = Some(object.clone());
                self.enter_call(&def, None, this, &[value], link, cx, Use::Discarded)?;
                return Ok(());
            }
        }
        if let Val::Object(Kind::Literal(shape)) = &object.val {
            let setters = shape.setters(name);
            if let ([c], true) = (&setters[..], object.exact && !shape.is_loose(name)) {
                self.accessor(c, object, &[value], link, cx)?;
                return Ok(());
            }
            for c in &setters {
                let inner = cx.guarded("the object has this accessor");
                let args = std::slice::from_ref(&value);
                self.aside(&object.sources(), |e| {
                    e.accessor(c, object, args, link.clone(), &inner)
                })?;
            }
            self.epoch += 1;
            let mut value = value.clone();
            if object.home != Home::Local {
                self.settle_in(&mut value, object, name);
            }
            shape.write(name.clone(), value, self.certain(shape, cx));
        } else if let Some(items) = object.items() {
            self.epoch += 1;
            items.publish();
            self.hold(items, &value);
        }
        self.wrote(target, cx);
        self.replace_member(object, name, &value);
        self.write_field(object, Some(name), &value, cx);
        if object.home != Home::Local {
            self.release(&value, "stored_callback", cx, 0)?;
        }
        Ok(())
    }

    /// Some properties of the source are not known.
    fn receive_any(&mut self, target: &Target<'_, 'a>, source: &Arg<'a>, cx: &Cx) -> Result<()> {
        let one = |e: &mut Self, part: &Target<'_, 'a>, cx: &Cx| e.receive_any(part, source, cx);
        if self.each_target(target, cx, one)? {
            return Ok(());
        }
        let object = &target.object;
        let link = || target.call.link.clone();
        if let Val::Object(Kind::Literal(shape)) = &object.val {
            let inner = cx.guarded("the source has this property");
            for c in shape.any_setter() {
                self.aside(&source.sources(), |e| {
                    e.accessor(&c, object, &[Arg::unknown()], link(), &inner)
                })?;
            }
        }
        let (class, statics) = match &object.val {
            Val::Object(Kind::Instance(class, ..)) => (Some(class.clone()), false),
            Val::Class(class) => (Some(class.clone()), true),
            _ => (None, false),
        };
        for def in class.map_or_else(Vec::new, |class| self.class_setters(class, statics)) {
            let inner = cx.guarded("the source has this property");
            self.aside(&source.sources(), |e| {
                let this = Some(object.clone());
                let given = [Arg::unknown()];
                e.enter_call(&def, None, this, &given, link(), &inner, Use::Discarded)
            })?;
        }
        if let Some(state) = object.state() {
            if state.may_be(Lock::Fixed) {
                self.risk();
            }
            self.epoch += 1;
            state.blur();
            state.mix(source.sources());
        }
        self.wrote(target, cx);
        Ok(())
    }
}
