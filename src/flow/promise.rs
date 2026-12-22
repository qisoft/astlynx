//! Promises: what they settle with and which callbacks run.
use super::{calls::Call, walk::Use, *};

/// Properties of the object that stands for the state of a new promise.
const FATE: &str = "fate";

impl<'a> Engine<'a, '_, '_> {
    /// `then`, `catch` and `finally`.
    pub(super) fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let fate = match &recv.val {
            Val::Object(Kind::Promise(_, fate)) => *fate,
            _ => Fate::Open,
        };
        let value = flat(recv);
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
        // How the next promise settles if this one fulfills, and if it rejects.
        let mut ends = [
            (value.clone(), Fate::Fulfills),
            (Arg::unknown(), Fate::Rejects),
        ];
        let possible = match fate {
            Fate::Open => [true, true],
            Fate::Fulfills => [true, false],
            Fate::Rejects => [false, true],
            Fate::Never => return Ok(promise_of(value, fate)),
        };
        // One promise either fulfills or rejects.
        let activation = self.activation();
        for (i, a) in call.args.iter().enumerate().take(2) {
            let mut handles = match call.name.as_str() {
                "finally" => [i == 0, i == 0],
                "catch" => [false, i == 0],
                _ => [i == 0, i == 1],
            };
            let misses = (0..2).any(|n| possible[n] && !handles[n]);
            (0..2).for_each(|n| handles[n] &= possible[n]);
            if handles == [false, false] {
                continue;
            }
            // Without a handler the await throws if the promise rejects.
            let alone = awaited && call.name == "then" && call.args.len() == 1;
            let mut inner = if !misses || alone {
                cx.clone()
            } else {
                let text = match handles[1] {
                    true => "the promise rejects",
                    false => "the promise fulfills",
                };
                cx.under(Guard {
                    text: text.into(),
                    at: Some((activation, 0)),
                    branch: usize::from(handles[1]),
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
            let risks = self.risks.len();
            let input = match handles {
                [true, false] => value.clone(),
                _ => Arg::unknown(),
            };
            let result = if self.overlaps || !awaited && call.usage != Use::Returned {
                // Other code runs before the callback does.
                self.again(|e| e.handler(call, a, input, &inner))?
            } else {
                self.handler(call, a, input, &inner)?
            };
            for step in &mut self.steps[first..] {
                step.late = true;
                step.returned = call.usage == Use::Returned && step.timing == Some("promise");
            }
            if !awaited {
                self.risks.truncate(risks);
            }
            // Anything else than a function is ignored.
            let Some((given, fails)) = result else {
                continue;
            };
            let next = match fails {
                true => Fate::Rejects,
                false => given.fate().doubted(),
            };
            for n in (0..2).filter(|n| handles[*n]) {
                if call.name != "finally" {
                    ends[n] = (flat(given.clone()), next);
                } else if matches!(next, Fate::Rejects | Fate::Never) || n == 0 {
                    ends[n].1 = next;
                }
            }
        }
        let ends = ends.into_iter().zip(possible).filter(|(_, p)| *p);
        let ends: Vec<_> = ends.map(|(end, _)| end).collect();
        let fate = ends.iter().map(|e| e.1).reduce(Fate::join);
        let values = ends.into_iter().filter(|e| e.1 != Fate::Rejects);
        let value = values.map(|e| e.0).reduce(Arg::join);
        Ok(promise_of(
            value.unwrap_or_else(Arg::unknown),
            fate.unwrap_or(Fate::Open),
        ))
    }

    /// Run a callback of a promise. The flag tells that it always throws.
    fn handler(
        &mut self,
        call: &Call<'a>,
        a: &Arg<'a>,
        input: Arg<'a>,
        cx: &Cx,
    ) -> Result<Option<(Arg<'a>, bool)>> {
        let mut given = None;
        let before = self.path.clone();
        // The promise that the callback returns settles the next one.
        let usage = match call.usage {
            Use::Awaited | Use::Joined => Use::Awaited,
            Use::Returned => Use::Returned,
            _ => Use::Value,
        };
        let end = self.arm(&before, &BTreeSet::new(), |e| {
            given = match &a.val {
                Val::Func(c) => {
                    Some(e.callback_on(call, c, c.receiver(None), &[input], cx, usage)?)
                }
                _ if a.callable() => {
                    e.unknown_callback(call, a, cx)?;
                    Some(Arg::unknown())
                }
                _ => None,
            };
            Ok(())
        })?;
        Ok(given.map(|given| (given, end.fails())))
    }

    /// `new Promise(executor)`.
    pub(super) fn promise_by(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let pending = Arg {
            home: Home::Unknown,
            ..Arg::unknown()
        };
        let Some(Val::Func(c)) = call.arg(0).map(|a| &a.val) else {
            self.escape(call, cx)?;
            return Ok(promise_of(pending, Fate::Open));
        };
        // The first of both functions that is called decides.
        let state = self.shape();
        let settle = |rejects| {
            let kind = Kind::Settle(state.clone(), rejects);
            Arg::object(kind, "resolve".into(), Home::Local)
        };
        let before = self.path.clone();
        let args = [settle(false), settle(true)];
        let (first, mark) = (self.steps.len(), self.risks.len());
        self.callback(call, c, &args, cx)?;
        // Nobody sees a throw unless the promise is awaited, and even then not
        // if it was settled before.
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined | Use::Returned);
        let mut steps = self.steps[first..].iter();
        let throws = steps.any(|s| s.kind == "error" && !s.caught) || self.risks.len() > mark;
        if throws || !awaited {
            let risk = self.risks.get(mark).copied();
            self.interrupted(first..self.steps.len(), risk);
        }
        if !awaited {
            self.risks.truncate(mark);
        }
        // A throw in the executor rejects the promise.
        let failed = std::mem::replace(&mut self.path, before).fails();
        let fate = match state.prop(FATE).map(|fate| fate.val) {
            Some(Val::Bool(true)) => Fate::Fulfills,
            Some(Val::Bool(false)) => Fate::Rejects,
            None if failed => Fate::Rejects,
            _ => Fate::Open,
        };
        Ok(promise_of(pending, fate))
    }

    /// A call of one of the functions that an executor gets.
    pub(super) fn settle_promise(
        &mut self,
        call: &Call<'a>,
        state: &Rc<Shape<'a>>,
        rejects: bool,
        cx: &Cx,
    ) {
        if state.prop(FATE).is_some() {
            return;
        }
        // It takes over the state of a promise.
        let taken = call.arg(0).map_or(Fate::Fulfills, Arg::fate);
        let fate = match taken {
            Fate::Fulfills => Arg::new(Val::Bool(!rejects)),
            _ if rejects || taken == Fate::Rejects => Arg::new(Val::Bool(false)),
            _ => Arg::unknown(),
        };
        state.write(FATE.into(), fate, self.certain(state, cx));
    }

    /// How `Promise.all` and its relatives settle for a list.
    pub(super) fn settled_list(&self, call: &Call<'a>, path: &str) -> Fate {
        let Some(items) = call.arg(0).and_then(|list| self.every_item(list)) else {
            return Fate::Open;
        };
        let rejects = |all: bool| match all {
            true => items.iter().all(Arg::rejects),
            false => items.iter().any(Arg::rejects),
        };
        match path {
            "Promise.race" if items.is_empty() => Fate::Never,
            "Promise.race" | "Promise.any" if rejects(true) => Fate::Rejects,
            "Promise.all" if rejects(false) => Fate::Rejects,
            _ => Fate::Open,
        }
    }
}

/// A promise never fulfills with another promise.
pub(super) fn flat(value: Arg) -> Arg {
    match value.val {
        Val::Object(Kind::Promise(inner, _)) => (*inner).clone(),
        _ => value,
    }
}

/// A promise for a value, or for what another promise fulfills with.
pub(super) fn promise_of(value: Arg<'_>, fate: Fate) -> Arg<'_> {
    let value = flat(value);
    let fresh = value.fresh.clone();
    let kind = Kind::Promise(Rc::new(value), fate);
    Arg {
        fresh,
        ..Arg::object(kind, String::new(), Home::Local)
    }
}
