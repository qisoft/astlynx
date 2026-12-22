//! Promises: what they settle with and which callbacks run.
use super::{calls::Call, walk::Use, *};

/// Properties of the object that stands for the state of a new promise.
const FATE: &str = "fate";
const PROMISE: &str = "promise";

/// The reason of a step that rejects a promise and lets the code go on.
pub(super) const REJECTED: &str = "rejected promise";

impl<'a> Engine<'a, '_, '_> {
    /// `then`, `catch` and `finally`.
    pub(super) fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let id = recv.id.clone();
        // Several calls of a chain begin at the same place.
        let own = format!("{}#{}", call.promise(), self.activation());
        self.follows(&[&id], &own);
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
            Fate::Never => {
                return Ok(Arg {
                    id: own,
                    ..promise_of(value, fate)
                })
            }
        };
        let handler = usize::from(call.name == "then");
        let handles = matches!(call.name.as_str(), "then" | "catch")
            && call.arg(handler).is_some_and(Arg::callable);
        match handles {
            true => self.handled(&id, true),
            // A failure that nobody has handled goes on.
            false => self.inherits(&id, &own),
        }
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
            if misses && alone {
                // It fails before the callback runs.
                self.risk();
            }
            if !awaited {
                // The code around has moved on when the callback fails.
                inner.caught = false;
                inner.sure = false;
                inner.once = false;
                inner.timing = inner.timing.or(Some("promise"));
            }
            let first = self.steps.len();
            let risks = self.risks.len();
            let input = match (call.name.as_str(), handles) {
                ("finally", _) => None,
                (_, [true, false]) => Some(value.clone()),
                _ => Some(Arg::unknown()),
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
                if !awaited && !step.caught && step.promises.is_empty() {
                    step.promises.insert(own.clone());
                }
            }
            if !awaited {
                self.risks.truncate(risks);
            }
            // Anything else than a function is ignored.
            let Some((given, ended)) = result else {
                continue;
            };
            self.inherits(&given.id, &own);
            self.follows(&[&given.id], &own);
            let next = match ended {
                Some(end) => end,
                None => given.fate().doubted(),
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
        let mut next = promise_of(
            value.unwrap_or_else(Arg::unknown),
            fate.unwrap_or(Fate::Open),
        );
        next.id = own;
        Ok(next)
    }

    /// Steps of a stored promise can still run from here on. The flag tells that
    /// the code has given way to them already.
    pub(super) fn wait_for(&mut self, promises: Vec<String>, group: usize, paused: bool) {
        if self.pending.len() >= MAX_STEPS {
            self.limited = true;
            return;
        }
        let since = self.steps.len();
        self.pending.push(Pending {
            promises,
            group,
            since,
            paused: paused.then_some(since),
        });
    }

    /// The code is suspended, so stored promises go on from this step.
    pub(super) fn give_way(&mut self, at: usize) {
        for p in &mut self.pending {
            p.paused.get_or_insert(at);
        }
    }

    /// Whoever waits for one of these promises, or for the new one, waits for
    /// the same steps.
    fn follows(&mut self, given: &[&str], id: &str) {
        for p in &mut self.pending {
            if p.promises.iter().any(|p| given.contains(&&**p)) {
                p.promises.push(id.to_owned());
            }
        }
    }

    /// The new promise takes over the failures of another one.
    fn inherits(&mut self, given: &str, id: &str) {
        for step in &mut self.steps {
            if !given.is_empty() && step.promises.contains(given) {
                step.promises.insert(id.to_owned());
            }
        }
    }

    /// Note which steps have run while these promises were pending.
    pub(super) fn meanwhile(&mut self, over: impl Fn(&Pending) -> bool) {
        for p in self.pending.iter().filter(|p| over(p)) {
            let since = p.since.min(self.steps.len());
            for (i, step) in self.steps.iter_mut().enumerate().skip(since) {
                let member = match p.paused.is_some_and(|at| at <= i) {
                    true => control::MEANWHILE,
                    false => control::AHEAD,
                };
                step.groups.push((p.group, member));
            }
        }
    }

    /// The code goes on after the promise has settled.
    pub(super) fn waited(&mut self, id: &str) {
        if !id.is_empty() {
            let settles = |p: &Pending| p.promises.iter().any(|p| p == id);
            self.meanwhile(settles);
            self.pending.retain(|p| !settles(p));
        }
    }

    /// Somebody waits for the promise and sees its failure. The flag tells that
    /// it ends there. Whoever waits for the promise once more sees it again.
    pub(super) fn handled(&mut self, id: &str, caught: bool) {
        if id.is_empty() {
            return;
        }
        if !caught {
            self.surfaces(id);
        }
        for step in self.steps.iter_mut().filter(|s| s.promises.contains(id)) {
            step.caught = caught;
            if !caught {
                step.promises.clear();
            }
        }
    }

    /// The failure of a promise ends the code around only from here on. What ran
    /// since then is done as well.
    pub(super) fn surfaces(&mut self, id: &str) {
        let own = |s: &Step| s.promises.contains(id);
        let fails = |s: &Step| own(s) && summary::can_fail(&s.kind);
        let first = self.steps.iter().position(fails);
        let Some(first) = first.filter(|_| !id.is_empty()) else {
            return;
        };
        if self.steps[first..].iter().all(own) {
            return;
        }
        // Those that the promise ran after for sure keep their order.
        let failing = self.steps[first..].iter().filter(|s| fails(s));
        let late = failing.map(|s| {
            let groups = s.groups.iter().filter(|g| g.1 == control::LATE);
            groups.map(|g| g.0).collect::<BTreeSet<_>>()
        });
        let late = late.reduce(|a, b| &a & &b).unwrap_or_default();
        let group = self.activation();
        for step in &mut self.steps[first..] {
            let ahead = |g: &(usize, usize)| g.1 == control::AHEAD && late.contains(&g.0);
            let member = match own(step) {
                true => control::AHEAD,
                false if step.groups.iter().any(ahead) => continue,
                false => control::UNSEEN,
            };
            step.groups.push((group, member));
        }
    }

    /// Run a callback of a promise. Returns its value and how it ends if it
    /// never returns.
    fn handler(
        &mut self,
        call: &Call<'a>,
        a: &Arg<'a>,
        input: Option<Arg<'a>>,
        cx: &Cx,
    ) -> Result<Option<(Arg<'a>, Option<Fate>)>> {
        let mut given = None;
        let before = self.path.clone();
        // The promise that the callback returns settles the next one.
        let usage = match call.usage {
            Use::Awaited | Use::Joined => Use::Awaited,
            Use::Returned => Use::Returned,
            _ => Use::Value,
        };
        let (first, risk) = (self.steps.len(), self.risks.len());
        let end = self.arm(&before, &BTreeSet::new(), |e| {
            given = match &a.val {
                Val::Func(c) => {
                    // It gets one value or none. All others are undefined.
                    let mut args: Vec<_> = input.into_iter().collect();
                    let count = c.def.call.params().items.len().max(args.len());
                    args.resize_with(count, || Arg::new(Val::Undefined));
                    Some(e.callback_on(call, c, c.receiver(None), &args, cx, usage)?)
                }
                _ if a.callable() => {
                    e.unknown_callback(call, a, cx)?;
                    Some(Arg::unknown())
                }
                _ => None,
            };
            Ok(())
        })?;
        let ended = end.fails().then(|| match self.stuck(&end, first, risk) {
            true => Fate::Never,
            false => Fate::Rejects,
        });
        Ok(given.map(|given| (given, ended)))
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
        let id = format!("{}#{}", call.promise(), self.activation());
        state.put(PROMISE.into(), Arg::stored(id.clone(), Home::Local));
        let settle = |rejects| {
            let kind = Kind::Settle(state.clone(), rejects);
            Arg::object(kind, "resolve".into(), Home::Local)
        };
        let before = self.path.clone();
        let args = [settle(false), settle(true)];
        let (first, mark) = (self.steps.len(), self.risks.len());
        // Only an await sees its failure.
        let inner = Cx {
            caught: false,
            ..cx.clone()
        };
        self.callback(call, c, &args, &inner)?;
        for step in &mut self.steps[first..] {
            if step.timing.is_none() && !step.caught && step.promises.is_empty() {
                step.promises.insert(id.clone());
            }
        }
        // Nobody sees a throw unless the promise is awaited, and even then not
        // if it was settled before.
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined | Use::Returned);
        let mut steps = self.steps[first..].iter();
        let stops = |s: &Step| s.kind == "error" && !s.caught && s.reason != REJECTED;
        let throws = steps.any(stops) || self.risks.len() > mark;
        if throws || !awaited {
            let risk = self.risks.get(mark).copied();
            self.interrupted(first..self.steps.len(), risk);
        }
        if !awaited {
            self.risks.truncate(mark);
        }
        // A throw in the executor rejects the promise.
        let end = std::mem::replace(&mut self.path, before);
        let failed = end.fails() && !self.stuck(&end, first, mark);
        let fate = match state.prop(FATE).map(|fate| fate.val) {
            Some(Val::Bool(true)) => Fate::Fulfills,
            Some(Val::Bool(false)) => Fate::Rejects,
            None if failed => Fate::Rejects,
            _ => Fate::Open,
        };
        Ok(Arg {
            id,
            ..promise_of(pending, fate)
        })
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
        let id = state.prop(PROMISE).map(|p| p.id).unwrap_or_default();
        if let Some(given) = call.arg(0).filter(|_| !rejects) {
            self.inherits(&given.id, &id);
            self.follows(&[&given.id], &id);
        }
        // It takes over the state of a promise.
        let taken = call.arg(0).map_or(Fate::Fulfills, Arg::fate);
        let fate = match taken {
            Fate::Fulfills => Arg::new(Val::Bool(!rejects)),
            _ if rejects || taken == Fate::Rejects => Arg::new(Val::Bool(false)),
            _ => Arg::unknown(),
        };
        if rejects {
            // Whoever awaits the promise sees it. The code here goes on.
            let link = call.link.clone();
            if let Some(step) = self.emit(cx, "error", "proven", REJECTED, link) {
                step.caught = false;
                step.promises.insert(id);
            }
        }
        state.write(FATE.into(), fate, self.certain(state, cx));
    }

    /// How `Promise.all` and its relatives settle for a list. The new promise
    /// takes over what those of the list fail with.
    pub(super) fn settled_list(&mut self, call: &Call<'a>, path: &str, id: &str) -> Fate {
        if matches!(path, "Promise.all" | "Promise.allSettled") {
            let list = call.arg(0).and_then(Arg::items);
            let list = list.map(|items| items.entries()).unwrap_or_default();
            let ids: Vec<_> = list.iter().map(|(_, a)| a.id.as_str()).collect();
            self.follows(&ids, id);
        }
        let Some(items) = call.arg(0).and_then(|list| self.every_item(list)) else {
            return Fate::Open;
        };
        let any = |fate| items.iter().any(|item| item.fate() == fate);
        // The first one that has settled already wins a race.
        let instant = |item: &Arg| match &item.val {
            Val::Object(Kind::Promise(_, fate)) => *fate == Fate::Fulfills && item.id.is_empty(),
            _ => item.constant(),
        };
        let wins = match path {
            "Promise.race" => items.iter().position(instant),
            _ => None,
        };
        let fulfills = path == "Promise.any" && any(Fate::Fulfills);
        for (i, item) in items.iter().enumerate() {
            // Nobody sees such a failure any more.
            let consumed = fulfills || wins.is_some_and(|first| first < i);
            match consumed || path == "Promise.allSettled" {
                true => self.handled(&item.id, true),
                false => self.inherits(&item.id, id),
            }
        }
        let all = |known: &[Fate]| items.iter().all(|item| known.contains(&item.fate()));
        use Fate::{Fulfills, Never, Open, Rejects};
        match path {
            "Promise.all" if any(Rejects) => Rejects,
            "Promise.all" if all(&[Fulfills]) => Fulfills,
            "Promise.all" if all(&[Fulfills, Never]) => Never,
            // No failure of its list reaches it.
            "Promise.allSettled" if any(Never) => Never,
            "Promise.allSettled" => Fulfills,
            "Promise.any" if any(Fulfills) => Fulfills,
            "Promise.any" if all(&[Rejects]) => Rejects,
            "Promise.any" if all(&[Rejects, Never]) => Never,
            "Promise.race" if wins == Some(0) => Fulfills,
            // A list without promises that settle leaves it open for good.
            "Promise.race" if all(&[Never]) => Never,
            "Promise.race" if all(&[Fulfills, Never]) => Fulfills,
            "Promise.race" if all(&[Rejects, Never]) => Rejects,
            _ => Open,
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
