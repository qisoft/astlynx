//! Which of several implementations a call can reach.
use super::{calls::Call, *};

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
            let (mut others, more) =
                self.implementers(&class.unit.clone(), &class.name.clone(), &c.def.name)?;
            others.retain(|d| (&d.unit.path, d.at) != (&c.def.unit.path, c.def.at));
            if more || !others.is_empty() {
                let mut all = vec![c.clone()];
                all.extend(
                    others
                        .into_iter()
                        .map(|def| Rc::new(Closure::new(def, None, c.this.clone()))),
                );
                // Those that the search did not reach stay open.
                self.limited |= more;
                let choice = Choice {
                    functions: all,
                    open: more,
                    ..Choice::default()
                };
                let (out, throws) = self.alternatives(call, &choice, cx, more)?;
                if throws {
                    self.path.leave(Exit::Throw);
                }
                return Ok(out);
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

    /// Every candidate stays visible. None of them is certain. The flag tells
    /// that there are no others and all of them throw.
    pub(super) fn alternatives(
        &mut self,
        call: &Call<'a>,
        choice: &Choice<'a>,
        cx: &Cx,
        more: bool,
    ) -> Result<(Arg<'a>, bool)> {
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
        let complete = !(more || choice.open) && choice.globals.is_empty();
        let mut throws = complete && all.iter().all(|c| bodies(&c));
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
            let end = self.arm(&before, &BTreeSet::new(), |e| {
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
            throws &= end.fails();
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
            if let Some(value) = self.global(call, path, &inner)? {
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
        Ok((out.unwrap_or_else(|| call.opaque()), throws))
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
        let (found, more) = self.implementers(unit, ty, &call.name)?;
        if found.is_empty() {
            if named {
                if let Some(kind) = self.spelled(call) {
                    return self.effectful(call, &kind, "call spelling model", cx);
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
        let (out, _) = self.alternatives(call, &choice, cx, more)?;
        Ok(out)
    }
}
