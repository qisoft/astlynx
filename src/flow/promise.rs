//! Promises: what they settle with and which callbacks run.
use super::{calls::Call, walk::Use, *};

/// Properties of the object that stands for the state of a new promise.
const FATE: &str = "fate";

impl<'a> Engine<'a, '_, '_> {
    /// `then`, `catch` and `finally`.
    pub(super) fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let rejects = call.recv.as_ref().is_some_and(Arg::rejects);
        let value = flat(call.recv.clone().unwrap_or_else(Arg::unknown));
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
        // How the next promise settles, by the outcome of this one.
        let mut fulfilled = (value.clone(), false);
        let mut failed = (Arg::unknown(), true);
        // One promise either fulfills or rejects.
        let activation = self.activation();
        for (i, a) in call.args.iter().enumerate().take(2) {
            let always = call.name == "finally";
            let handler = call.name == "catch" || i == 1;
            if always && i > 0 || rejects && !handler && !always {
                continue;
            }
            // Without a handler the await throws if the promise rejects.
            let alone = awaited && call.name == "then" && call.args.len() == 1;
            let mut inner = if always || rejects || alone {
                cx.clone()
            } else {
                let text = match handler {
                    true => "the promise rejects",
                    false => "the promise fulfills",
                };
                cx.under(Guard {
                    text: text.into(),
                    at: Some((activation, 0)),
                    branch: usize::from(handler),
                    of: 2,
                })
            };
            if !awaited {
                // The code around has moved on when the callback fails.
                inner.caught = false;
                inner.sure = false;
                inner.once = false;
                inner.timing = inner.timing.or(Some("promise"));
            }
            let first = self.steps.len();
            let mut given = Arg::unknown();
            let before = self.path.clone();
            let end = self.arm(&before, &BTreeSet::new(), |e| {
                match &a.val {
                    Val::Func(c) => {
                        let input = match handler || always {
                            true => Arg::unknown(),
                            false => value.clone(),
                        };
                        given = e.callback(call, c, &[input], &inner)?;
                    }
                    _ if a.callable() => e.unknown_callback(call, a, &inner)?,
                    // Anything else than a function is ignored.
                    _ => given = Arg::new(Val::Rest),
                }
                Ok(())
            })?;
            for step in &mut self.steps[first..] {
                step.late = true;
                step.returned = call.usage == Use::Returned && step.timing == Some("promise");
            }
            if matches!(given.val, Val::Rest) {
                continue;
            }
            let fails = end.fails() || given.rejects();
            if always {
                fulfilled.1 |= fails;
            } else if handler {
                failed = (flat(given), fails);
            } else {
                fulfilled = (flat(given), fails);
            }
        }
        Ok(match (rejects || fulfilled.1, failed.1) {
            (true, true) => promise_of(Arg::unknown(), true),
            (true, false) => promise_of(failed.0, false),
            (false, true) => promise_of(fulfilled.0, false),
            (false, false) => promise_of(fulfilled.0.join(failed.0), false),
        })
    }

    /// `new Promise(executor)`.
    pub(super) fn promise_by(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let pending = Arg {
            home: Home::Unknown,
            ..Arg::unknown()
        };
        let Some(Val::Func(c)) = call.arg(0).map(|a| &a.val) else {
            self.escape(call, cx)?;
            return Ok(promise_of(pending, false));
        };
        // The first of both functions that is called decides.
        let state = self.shape();
        let settle = |rejects| {
            let kind = Kind::Settle(state.clone(), rejects);
            Arg::object(kind, "resolve".into(), Home::Local)
        };
        let before = self.path.clone();
        let args = [settle(false), settle(true)];
        self.callback(call, c, &args, cx)?;
        // A throw in the executor rejects the promise.
        let failed = std::mem::replace(&mut self.path, before).fails();
        let rejects = match state.prop(FATE).map(|fate| fate.val) {
            Some(Val::Bool(fulfills)) => !fulfills,
            Some(_) => false,
            None => failed,
        };
        Ok(promise_of(pending, rejects))
    }

    /// A call of one of the functions that an executor gets.
    pub(super) fn settle_promise(
        &mut self,
        call: &Call<'a>,
        state: &Rc<Shape<'a>>,
        rejects: bool,
        cx: &Cx,
    ) {
        let taken = call.arg(0).is_some_and(Arg::rejects);
        if state.prop(FATE).is_none() {
            let fulfills = Arg::new(Val::Bool(!(rejects || taken)));
            state.write(FATE.into(), fulfills, self.certain(state, cx));
        }
    }

    /// A list of promises that `Promise.all` waits for.
    pub(super) fn all_of(&self, call: &Call<'a>) -> bool {
        let items = call.arg(0).and_then(|list| self.every_item(list));
        items.is_some_and(|items| items.iter().any(Arg::rejects))
    }
}

/// A promise never fulfills with another promise.
pub(super) fn flat(value: Arg) -> Arg {
    match value.val {
        Val::Object(Kind::Promise(inner, _)) => (*inner).clone(),
        _ => value,
    }
}

/// The promise that an async function returns for a value.
pub(super) fn promise_of(value: Arg<'_>, rejects: bool) -> Arg<'_> {
    if matches!(value.val, Val::Object(Kind::Promise(..))) && !rejects {
        return value;
    }
    let value = flat(value);
    let fresh = value.fresh.clone();
    let kind = Kind::Promise(Rc::new(value), rejects);
    Arg {
        fresh,
        ..Arg::object(kind, String::new(), Home::Local)
    }
}
