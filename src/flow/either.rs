//! A value that is one of several objects. Each of them is followed as an
//! alternative of its own.
use super::{calls::Call, *};

/// Objects with the function that a call of each one reaches.
pub(super) type Callees<'a> = Vec<(Arg<'a>, Arg<'a>)>;

impl<'a> Engine<'a, '_, '_> {
    /// Run something for every object that the value may be. Exactly one of
    /// them is the value, and what selects it decides about the result as well.
    pub(super) fn each_part(
        &mut self,
        (whole, parts): (&Arg<'a>, &[Arg<'a>]),
        text: &str,
        cx: &Cx,
        mut run: impl FnMut(&mut Self, &Arg<'a>, &Cx) -> Result<Arg<'a>>,
    ) -> Result<Arg<'a>> {
        let parts = &self.distinct(parts)[..];
        if let [only] = parts {
            return run(self, only, cx);
        }
        let activation = self.activation();
        let before = self.path.clone();
        let (step, risk) = (self.steps.len(), self.risks.len());
        let mut out: Option<Arg> = None;
        let mut ends = vec![];
        let fresh = whole.choosing();
        let mut same = true;
        for (branch, part) in parts.iter().enumerate() {
            let guard = Guard {
                text: format!("{text} is {}", name(part, branch)),
                at: Some((activation, 0)),
                branch,
                of: parts.len(),
            };
            if matches!(part.val, Val::Rest) {
                self.limited = true;
            }
            let mut value = Arg::unknown();
            let end = self.arm(&before, &fresh, |e| {
                value = run(e, part, &cx.under(guard))?;
                Ok(())
            })?;
            ends.push(end);
            out = Some(match out {
                Some(old) => {
                    same &= old.identical(&value);
                    old.join(value)
                }
                None => value,
            });
        }
        self.end_all(&ends, step, risk);
        let mut out = out.unwrap_or_else(Arg::unknown);
        if !same {
            out.fresh.extend(fresh);
        }
        Ok(out)
    }

    /// Instances of one class count once unless the walk knows a difference.
    fn distinct(&mut self, parts: &[Arg<'a>]) -> Vec<Arg<'a>> {
        let mut out: Vec<Arg> = vec![];
        for part in parts {
            let known = out
                .iter_mut()
                .find(|p| p.same_class(part) && !(self.special(p) || self.special(part)));
            match known {
                Some(known) => {
                    // Nobody can tell which of them the code below changes.
                    for state in [&*known, part].into_iter().filter_map(Arg::state) {
                        state.blur();
                        self.epoch += 1;
                    }
                    if let Val::Object(Kind::Instance(_, _, fields)) = &mut known.val {
                        *fields = None;
                    }
                    known.exact = false;
                    if known.home < part.home {
                        (known.id, known.home) = (part.id.clone(), part.home);
                    }
                    known.present &= part.present;
                    known.fresh.extend(part.fresh.iter().cloned());
                }
                None => out.push(part.clone()),
            }
        }
        out
    }

    /// The instance has functions or containers of its own.
    fn special(&self, object: &Arg<'a>) -> bool {
        let id = members::bare(&object.id);
        let own = |v: &Arg| v.state().is_some() || matches!(v.val, Val::Func(_) | Val::Any(_));
        self.replaced.keys().any(|(other, _)| *other == id)
            || object
                .state()
                .is_some_and(|s| s.entries().iter().any(|(_, v)| own(v)))
    }

    /// Reads the property of every object that the value may be. The values
    /// stay with their objects.
    pub(super) fn callees(
        &mut self,
        f: &Rc<Frame<'a>>,
        given: (&Arg<'a>, &[Arg<'a>]),
        name: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<(Arg<'a>, Callees<'a>)> {
        let text = compact(f.unit.slice(span), 60);
        let mut each = vec![];
        let value = self.each_part(given, &text, cx, |e, part, cx| {
            let value = e.get(f, part, name, span, cx)?;
            each.push((part.clone(), value.clone()));
            Ok(value)
        })?;
        Ok((value, each))
    }

    /// A method call on one of several objects.
    pub(super) fn dispatch_each(
        &mut self,
        call: &Call<'a>,
        given: (&Arg<'a>, &[Arg<'a>]),
        cx: &Cx,
        named: bool,
    ) -> Result<Arg<'a>> {
        let object = call.text.rsplit_once('.').map_or("the object", |x| x.0);
        self.each_part(given, object, cx, |e, part, cx| {
            let call = Call {
                recv: Some(part.clone()),
                ..call.clone()
            };
            // Its getter has run already.
            let same = |p: &Arg<'a>| p.identical(part) || p.same_class(part) && p.id == part.id;
            let known = call.each.iter().find(|(p, _)| same(p));
            let value = match known {
                Some((_, value)) => value.clone(),
                None => e.member(part, &call.name),
            };
            e.dispatch(&call, value, cx, named)
        })
    }
}

/// What tells the object apart for people.
fn name(part: &Arg, at: usize) -> String {
    match &part.val {
        Val::Object(Kind::Instance(class, ..)) if !class.name.is_empty() => class.name.clone(),
        Val::Object(Kind::External(module, _)) => module.clone(),
        Val::Object(Kind::Interface(_, name)) => name.clone(),
        Val::Object(Kind::Settle(_, rejects)) => match rejects {
            true => format!("reject function {}", at + 1),
            false => format!("resolve function {}", at + 1),
        },
        _ if !part.id.is_empty() => label(&part.id, ""),
        _ => format!("object {}", at + 1),
    }
}
