//! Copies and texts of whole objects: which accessors run, and what arrives.
use super::{
    calls::Call,
    members::{of_class, Member},
    walk::Use,
    *,
};

/// Objects inside of objects that a copy or a text includes.
const MAX_SERIALIZED: usize = 32;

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
            let all = all.collect::<Option<Vec<_>>>()?;
            let mut seen = HashSet::new();
            let once = all.into_iter().filter(|name| seen.insert(name.clone()));
            Some(once.collect::<Vec<_>>())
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

    /// What a replacer has returned is printed like any other value.
    pub(super) fn replaced_by(&mut self, call: &Call<'a>, value: &Arg<'a>, cx: &Cx) -> Result<()> {
        let inner = cx.guarded("the replacer returns this value");
        self.aside(&value.sources(), |e| {
            e.serialize_parts(call, value, &Text::Whole, &inner, &mut vec![])?;
            Ok(Arg::unknown())
        })?;
        Ok(())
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
        if let Some(parts) = value.either() {
            self.each_part((value, &parts), "the value", cx, |e, part, cx| {
                fresh.extend(e.serialize(call, part, (text, key), cx, around)?);
                Ok(Arg::unknown())
            })?;
            fresh.extend(value.choosing());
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
        let names = match text {
            // They decide about the order as well.
            Text::Only(names) if !list => {
                self.inherited_getters(call, value, names, cx)?;
                let has = |name: &&Rc<str>| shape.prop(name).is_some() || shape.has_getter(name);
                names.iter().filter(has).cloned().collect()
            }
            _ => shape.names(),
        };
        for name in names.into_iter().filter(|name| !hidden(name)) {
            if self.path.dead {
                break;
            }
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

    /// A list of names also reaches the getters of a class.
    fn inherited_getters(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        names: &[Rc<str>],
        cx: &Cx,
    ) -> Result<()> {
        let Val::Object(Kind::Instance(class, ..)) = &value.val else {
            return Ok(());
        };
        for name in names {
            let member = self.class_member(class, name, false);
            if let Some(Member::Method(def, MethodDefinitionKind::Get)) = member {
                let (this, link) = (Some(value.clone()), call.link.clone());
                self.enter_call(&def, None, this, &[], link, cx, Use::Value)?;
            }
        }
        Ok(())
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
}
