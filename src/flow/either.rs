//! A value that is one of several objects. Each of them is followed as an
//! alternative of its own.
use super::{calls::Call, *};

impl<'a> Engine<'a, '_, '_> {
    /// Run something for every object that the value may be. Exactly one of
    /// them is the value.
    pub(super) fn each_part(
        &mut self,
        parts: &[Arg<'a>],
        text: &str,
        cx: &Cx,
        mut run: impl FnMut(&mut Self, &Arg<'a>, &Cx) -> Result<Arg<'a>>,
    ) -> Result<Arg<'a>> {
        let activation = self.activation();
        let before = self.path.clone();
        let mut out: Option<Arg> = None;
        let mut throws = true;
        for (branch, part) in parts.iter().enumerate() {
            let guard = Guard {
                text: format!("{text} is {}", name(part, branch)),
                at: Some((activation, 0)),
                branch,
                of: parts.len(),
            };
            let mut value = Arg::unknown();
            let end = self.arm(&before, &BTreeSet::new(), |e| {
                value = run(e, part, &cx.under(guard))?;
                Ok(())
            })?;
            throws &= end.fails();
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        if throws {
            self.path.leave(Exit::Throw);
        }
        Ok(out.unwrap_or_else(Arg::unknown))
    }

    /// A method call on one of several objects.
    pub(super) fn dispatch_each(
        &mut self,
        call: &Call<'a>,
        parts: &[Arg<'a>],
        cx: &Cx,
        named: bool,
    ) -> Result<Arg<'a>> {
        let object = call.text.rsplit_once('.').map_or("the object", |x| x.0);
        self.each_part(parts, object, cx, |e, part, cx| {
            let call = Call {
                recv: Some(part.clone()),
                ..call.clone()
            };
            let value = e.member(part, &call.name);
            e.dispatch(&call, value, cx, named)
        })
    }
}

/// What tells the object apart for people.
fn name(part: &Arg, at: usize) -> String {
    match &part.val {
        Val::Object(Kind::Instance(class, _)) if !class.name.is_empty() => class.name.clone(),
        Val::Object(Kind::External(module, _)) => module.clone(),
        Val::Object(Kind::Interface(_, name)) => name.clone(),
        _ if !part.id.is_empty() => label(&part.id, ""),
        _ => format!("object {}", at + 1),
    }
}
