//! Which of several implementations a call can reach.
use super::{calls::Call, walk::Use, *};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn function(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let recv = call.recv.as_ref();
        if let (true, Some(Val::Object(Kind::Instance(class, true, _)))) =
            (c.def.class.is_some(), recv.map(|r| &r.val))
        {
            // A subclass may be behind the object, and behind `this` as well.
            let kind = MethodDefinitionKind::Method;
            let (mut others, more) =
                self.implementers(&class.unit.clone(), &class.name.clone(), &c.def.name, kind)?;
            others.retain(|d| (&d.unit.path, d.at) != (&c.def.unit.path, c.def.at));
            if more || !others.is_empty() {
                return self.overridden_by(call, c, others, more, cx);
            }
        }
        if c.def.call.body().is_none() {
            return self.unresolved(call, "declaration without a body", cx);
        }
        self.enter_call(
            &c.def.clone(),
            c.scope.clone(),
            c.receiver(call.recv.as_ref()),
            &c.given(&call.args),
            call.link.clone(),
            cx,
            call.usage,
        )
    }

    /// The function or one of those that take its place in a subclass.
    fn overridden_by(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        others: Vec<Rc<Def<'a>>>,
        more: bool,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let mut all = vec![c.clone()];
        let others = others.into_iter();
        all.extend(others.map(|def| Rc::new(Closure::new(def, None, c.this.clone()))));
        // Those that the search did not reach stay open.
        self.limited |= more;
        let choice = Choice {
            functions: all,
            open: more,
            ..Choice::default()
        };
        let (out, end) = self.alternatives(call, (&choice, &BTreeSet::new()), cx, more)?;
        self.path.ended(end);
        Ok(out)
    }

    /// Run the accessor of an instance, or one that overrides it.
    pub(super) fn property(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        def: Rc<Def<'a>>,
        given: Option<Arg<'a>>,
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let (kind, usage) = match given {
            Some(_) => (MethodDefinitionKind::Set, Use::Discarded),
            None => (MethodDefinitionKind::Get, Use::Value),
        };
        let args: Vec<_> = given.into_iter().collect();
        if let Val::Object(Kind::Instance(class, true, _)) = &object.val {
            let (unit, ty) = (class.unit.clone(), class.name.clone());
            let (mut others, more) = self.implementers(&unit, &ty, &def.name, kind)?;
            others.retain(|d| (&d.unit.path, d.at) != (&def.unit.path, def.at));
            if more || !others.is_empty() {
                let call = self.access(f, object, &def.name, args, usage, span);
                let own = Rc::new(Closure::new(def, None, Some(object.clone())));
                return self.overridden_by(&call, &own, others, more, cx);
            }
        }
        let link = self.link(&f.unit, span);
        let this = Some(object.clone());
        self.enter_call(&def, None, this, &args, link, cx, usage)
    }

    /// Accessors of project classes behind a declared interface. None if no
    /// known class has one.
    pub(super) fn declared_property(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        name: &str,
        given: Option<Arg<'a>>,
        span: Span,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let Val::Object(Kind::Interface(unit, ty)) = &object.val else {
            return Ok(None);
        };
        let (kind, usage) = match given {
            Some(_) => (MethodDefinitionKind::Set, Use::Discarded),
            None => (MethodDefinitionKind::Get, Use::Value),
        };
        let (found, more) = self.implementers(&unit.clone(), &ty.clone(), name, kind)?;
        if found.is_empty() {
            return Ok(None);
        }
        let call = self.access(f, object, name, given.into_iter().collect(), usage, span);
        let this = |def| Rc::new(Closure::new(def, None, Some(object.clone())));
        let choice = Choice {
            functions: found.into_iter().map(this).collect(),
            open: more,
            ..Choice::default()
        };
        let known = (&choice, &BTreeSet::new());
        Ok(Some(self.alternatives(&call, known, cx, more)?.0))
    }

    /// The call of an accessor that a read or a write of a property makes.
    fn access(
        &self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        name: &str,
        args: Vec<Arg<'a>>,
        usage: Use,
        span: Span,
    ) -> Call<'a> {
        let text = compact(f.unit.slice(span), 80);
        Call {
            unit: f.unit.clone(),
            recv: Some(object.clone()),
            name: name.into(),
            raw: text.clone(),
            text,
            args,
            link: self.link(&f.unit, span),
            new: false,
            usage,
            each: vec![],
            fetch: false,
        }
    }

    fn report<'d>(
        &mut self,
        call: &Call<'a>,
        all: impl Iterator<Item = &'d Rc<Def<'a>>>,
        more: bool,
    ) where
        'a: 'd,
    {
        if self.silent > 0 || self.candidates.len() >= 32 {
            return;
        }
        let rows: Vec<_> = all
            .map(|d| {
                let (line, column) = d.unit.pos(d.at);
                let owner = d.class.as_ref().map(|c| c.name.clone()).unwrap_or_default();
                json!({"path":d.unit.path,"line":line,"column":column,"name":d.name,"owner":owner})
            })
            .collect();
        let mut distinct: Vec<Value> = vec![];
        for row in rows {
            if !distinct.contains(&row) {
                distinct.push(row);
            }
        }
        let rows = distinct;
        let row =
            json!({"site":call.link.json(),"via":call.link.via,"candidates":rows,"more":more});
        if !self.candidates.contains(&row) {
            self.candidates.push(row);
        }
    }

    /// Every candidate stays visible. None of them is certain. If there are no
    /// others and none of them returns, the result tells how they end. The
    /// sources tell what selects one.
    pub(super) fn alternatives(
        &mut self,
        call: &Call<'a>,
        (choice, fresh): (&Choice<'a>, &BTreeSet<String>),
        cx: &Cx,
        more: bool,
    ) -> Result<(Arg<'a>, Option<Fate>)> {
        let all = &choice.functions;
        let bodies = |c: &&Rc<Closure<'a>>| c.def.call.body().is_some();
        let omitted = all
            .iter()
            .filter(bodies)
            .count()
            .saturating_sub(ALTERNATIVES);
        let more = more || omitted > 0;
        if !all.is_empty() {
            self.report(call, all.iter().map(|c| &c.def), more);
        }
        let single = all.len() == 1 && choice.globals.is_empty() && !more;
        let mut out: Option<Arg> = None;
        let complete = !(more || choice.open) && all.iter().all(|c| bodies(&c));
        let mut ends = vec![];
        let (first, risk) = (self.steps.len(), self.risks.len());
        let activation = self.activation();
        for (i, c) in all.iter().filter(bodies).enumerate().take(ALTERNATIVES) {
            let label = match &c.def.class {
                Some(class) if !class.name.is_empty() => format!("{}.{}", class.name, c.def.name),
                _ => c.def.name.clone(),
            };
            let label = if label.is_empty() {
                format!("the function at line {}", c.def.unit.line(c.def.at))
            } else {
                label
            };
            let guard = if single {
                format!("{} selects {label}", call.text)
            } else {
                format!("{} is {label}", call.text)
            };
            let guard = Guard {
                text: guard,
                at: Some((activation, 0)),
                branch: i,
                of: 0,
            };
            let before = self.path.clone();
            let mut value = Arg::unknown();
            let end = self.arm(&before, fresh, |e| {
                value = e.enter_call(
                    &c.def,
                    c.scope.clone(),
                    c.receiver(call.recv.as_ref()),
                    &c.given(&call.args),
                    call.link.clone(),
                    &cx.under(guard),
                    call.usage,
                )?;
                Ok(())
            })?;
            ends.push(end);
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        for (i, path) in choice.globals.iter().enumerate() {
            let inner = cx.under(Guard {
                text: format!("{} is {path}", call.text),
                at: Some((activation, 0)),
                branch: ALTERNATIVES + i,
                of: 0,
            });
            let before = self.path.clone();
            let mut value = None;
            let end = self.arm(&before, fresh, |e| {
                value = e.global(call, path, &inner)?;
                Ok(())
            })?;
            ends.push(end);
            if let Some(value) = value {
                out = Some(match out {
                    Some(old) => old.join(value),
                    None => value,
                });
            }
        }
        if choice.open || omitted > 0 {
            self.limited |= omitted > 0;
            let inner = cx.guarded(format!("{} is another function", call.text));
            let reason = match omitted {
                0 => "not every candidate is known".to_owned(),
                n => format!("{n} more known candidates were not followed"),
            };
            let value = self.unresolved(call, &reason, &inner)?;
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        let fails = complete && !ends.is_empty() && ends.iter().all(Path::fails);
        let end = fails.then(
            || match ends.iter().all(|end| self.stuck(end, first, risk)) {
                true => Fate::Never,
                false => Fate::Rejects,
            },
        );
        Ok((out.unwrap_or_else(|| call.opaque()), end))
    }

    /// The receiver has a declared type without an implementation of its own.
    pub(super) fn declared(
        &mut self,
        call: &Call<'a>,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        cx: &Cx,
        named: bool,
    ) -> Result<Arg<'a>> {
        let (found, more) =
            self.implementers(unit, ty, &call.name, MethodDefinitionKind::Method)?;
        if found.is_empty() {
            if named {
                if let Some(kind) = self.spelled(call) {
                    let model = (kind.as_str(), call.name.as_str());
                    return self.effectful(call, model, "call spelling model", cx);
                }
            }
            return self.unresolved(call, "no implementation found for the declared type", cx);
        }
        let all: Vec<_> = found
            .into_iter()
            .map(|def| Rc::new(Closure::new(def, None, call.recv.clone())))
            .collect();
        self.effect(
            call,
            cx,
            "dispatch",
            "unknown",
            "declared type, runtime implementation not proven",
        );
        self.escape(call, cx)?;
        let choice = Choice {
            functions: all,
            ..Choice::default()
        };
        let (out, _) = self.alternatives(call, (&choice, &BTreeSet::new()), cx, more)?;
        Ok(out)
    }
}
