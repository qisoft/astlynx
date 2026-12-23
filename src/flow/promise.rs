//! Promises: what they settle with and which callbacks run.
use super::{calls::Call, walk::Use, *};

/// Properties of the object that stands for the state of a new promise.
const FATE: &str = "fate";
const VALUE: &str = "value";
const REASON: &str = "reason";
/// Where the walk was when it called one of both functions. What follows there
/// cannot settle the promise once more.
const CLOSED: &str = "closed";
const PROMISE: &str = "promise";
/// Calls around the code that settles it.
const DEPTH: &str = "depth";
/// Steps before it settled for sure, and whether anything could throw before.
const SETTLED: &str = "settled";
const DOUBTED: &str = "doubted";
/// It did not have to wait for another promise.
const EARLY: &str = "early";
/// Risks known before the executor starts.
const MARK: &str = "mark";

/// The reason of a step that rejects a promise and lets the code go on.
pub(super) const REJECTED: &str = "rejected promise";

impl<'a> Engine<'a, '_, '_> {
    /// `then`, `catch` and `finally`.
    pub(super) fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let id = recv.id.clone();
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
        if awaited {
            // The callbacks run after everything that settles it. Other code
            // goes on before that.
            self.waited(&id);
            self.give_way(self.steps.len());
        }
        // Several calls of a chain begin at the same place.
        let own = format!("{}#{}", call.promise(), self.activation());
        self.follows(&[&id], &own);
        let fate = match &recv.val {
            Val::Object(Kind::Promise(_, fate)) => *fate,
            _ => Fate::Open,
        };
        let value = flat(recv);
        let reason = match fate {
            Fate::Rejects => value.clone(),
            _ => Arg::unknown(),
        };
        // How the next promise settles if this one fulfills, and if it rejects.
        let mut ends = [
            (value.clone(), Fate::Fulfills),
            (reason.clone(), Fate::Rejects),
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
            && call.arg(handler).is_some_and(certainly_callable);
        match handles {
            true => self.handled(&id, true, cx),
            // A failure that nobody has handled goes on.
            false => self.inherits(&id, &own, cx),
        }
        // Somebody can wait for the new promise later on.
        let stored = matches!(call.usage, Use::Value | Use::Settled);
        let mut groups = self.awaited_groups(&id);
        let new = (stored && groups.is_empty()).then(|| self.activation());
        groups.extend(new);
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
                if !stored {
                    inner.timing = inner.timing.or(Some("promise"));
                }
            }
            let first = self.steps.len();
            let risks = self.risks.len();
            let input = match (call.name.as_str(), handles) {
                ("finally", _) => None,
                (_, [true, false]) => Some(value.clone()),
                _ => Some(reason.clone()),
            };
            let input: Vec<_> = input.into_iter().collect();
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
                    step.promises.insert(own.clone(), Carry::Open);
                }
                if !awaited {
                    let late = groups.iter().map(|group| (*group, control::LATE));
                    step.groups.extend(late);
                }
            }
            if !awaited {
                self.risks.truncate(risks);
            }
            // Anything else than a function is ignored.
            let Some((given, ended)) = result else {
                continue;
            };
            let given = match ended {
                None => self.adopted(call, given, &inner)?,
                Some(_) => given,
            };
            self.inherits(&given.id, &own, &inner);
            self.follows(&[&given.id], &own);
            let next = match ended {
                Some(end) => end,
                None => given.fate().doubted(),
            };
            for n in (0..2).filter(|n| handles[*n]) {
                if call.name != "finally" {
                    let end = (flat(given.clone()), next);
                    ends[n] = match certainly_callable(a) {
                        true => end,
                        // The promise may go on as if there was no callback.
                        false => {
                            let (value, fate) = ends[n].clone();
                            (value.join(end.0), fate.join(end.1))
                        }
                    };
                } else if matches!(next, Fate::Rejects | Fate::Never) {
                    ends[n] = (flat(given.clone()), next);
                } else if n == 0 {
                    ends[n].1 = next;
                }
            }
        }
        if let Some(group) = new {
            self.wait_for(vec![own.clone()], group, false);
        }
        let ends = ends.into_iter().zip(possible).filter(|(_, p)| *p);
        let ends: Vec<_> = ends.map(|(end, _)| end).collect();
        let fate = ends.iter().map(|e| e.1).reduce(Fate::join);
        let fails = fate == Some(Fate::Rejects);
        let values = ends.into_iter().filter(|e| fails || e.1 != Fate::Rejects);
        let value = values.map(|e| e.0).reduce(Arg::join);
        let mut next = promise_of(
            value.unwrap_or_else(Arg::unknown),
            fate.unwrap_or(Fate::Open),
        );
        next.id = own;
        Ok(next)
    }

    /// Run a callback of a promise. Returns its value and how it ends if it
    /// never returns.
    fn handler(
        &mut self,
        call: &Call<'a>,
        a: &Arg<'a>,
        input: Vec<Arg<'a>>,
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
                    // All others are undefined.
                    let mut args = input;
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
        // Nobody knows what it has thrown.
        Ok(given.map(|given| match ended {
            Some(_) => (Arg::unknown(), ended),
            None => (given, None),
        }))
    }

    /// `new Promise(executor)`.
    pub(super) fn promise_by(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        match call.arg(0).map(|a| &a.val) {
            Some(Val::Func(c)) => self.settled_by(call, c, c.receiver(None), cx),
            _ if call.arg(0).is_none_or(never_callable) => {
                let link = call.link.clone();
                self.emit(cx, "error", "proven", "the executor is no function", link);
                self.path.leave(Exit::Throw);
                Ok(Arg::unknown())
            }
            _ => {
                self.escape(call, cx)?;
                Ok(promise_of(someday(), Fate::Open))
            }
        }
    }

    /// A promise takes over how an object with a `then` method settles. The
    /// platform calls that method once the code around has given way.
    pub(super) fn adopted(&mut self, call: &Call<'a>, value: Arg<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let first = self.steps.len();
        let waits = matches!(call.usage, Use::Awaited | Use::Joined | Use::Returned);
        if waits && call.usage != Use::Returned && value.state().is_some() {
            self.give_way(first);
        }
        let out = self.adopted_now(call, value, cx)?;
        if !waits && self.steps.len() > first {
            let group = self.activation();
            for step in &mut self.steps[first..] {
                (step.sure, step.once, step.late) = (false, false, true);
                step.groups.push((group, control::LATE));
            }
            self.wait_for(vec![out.id.clone()], group, false);
        }
        if call.usage == Use::Returned {
            // The function has returned its own promise by then.
            self.steps[first..].iter_mut().for_each(|s| s.late = true);
        }
        Ok(out)
    }

    fn adopted_now(&mut self, call: &Call<'a>, value: Arg<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let other = match &value.val {
            Val::Object(Kind::Literal(shape)) => shape.has_getter("then"),
            Val::Object(Kind::Instance(..)) => false,
            _ => return Ok(value),
        };
        if other {
            self.limited = true;
            return Ok(promise_of(someday(), Fate::Open));
        }
        let then = self.member(&value, "then");
        let this = Some(value.clone());
        match &then.val {
            Val::Func(c) if value.exact && then.exact => {
                let out = self.settled_by(call, c, this, cx)?;
                // The method has not run yet.
                self.settled.remove(&out.id);
                Ok(out)
            }
            Val::Func(c) => {
                let inner = cx.guarded("the object has this then method");
                let run = |e: &mut Self| e.settled_by(call, c, this, &inner);
                let id = self.aside(&value.sources(), run)?.id;
                Ok(Arg {
                    id,
                    ..promise_of(someday(), Fate::Open)
                })
            }
            Val::Any(_) => {
                self.unknown_callback(call, &then, cx)?;
                Ok(promise_of(someday(), Fate::Open))
            }
            _ => Ok(value),
        }
    }

    /// The same for a value that the code waits for or returns.
    pub(super) fn awaited(
        &mut self,
        f: &Rc<Frame<'a>>,
        value: Arg<'a>,
        span: Span,
        usage: Use,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if !matches!(
            value.val,
            Val::Object(Kind::Literal(_) | Kind::Instance(..))
        ) {
            return Ok(value);
        }
        let link = self.link(&f.unit, span);
        let call = Call {
            unit: f.unit.clone(),
            recv: Some(value.clone()),
            name: "then".into(),
            text: link.via.clone(),
            raw: link.via.clone(),
            args: vec![],
            link,
            new: false,
            usage,
            each: vec![],
            fetch: false,
        };
        self.adopted(&call, value, cx)
    }

    /// The promise of an async function takes over what the function returns.
    pub(super) fn passed_on(
        &mut self,
        f: &Rc<Frame<'a>>,
        value: Arg<'a>,
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        match f.promises.get() {
            true => self.awaited(f, value, span, Use::Returned, cx),
            false => Ok(value),
        }
    }

    /// The promise that this code settles through its two arguments.
    fn settled_by(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        this: Option<Arg<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        // The first of both functions that is called decides.
        let state = self.shape();
        let id = format!("{}#{}", call.promise(), self.activation());
        state.put(PROMISE.into(), Arg::stored(id.clone(), Home::Local));
        let depth = self.stack.len() as f64;
        state.put(DEPTH.into(), Arg::new(Val::Num(depth)));
        let settle = |rejects| {
            let kind = Kind::Settle(state.clone(), rejects);
            let name = if rejects { "reject" } else { "resolve" };
            Arg::object(kind, format!("{name} of {id}"), Home::Local)
        };
        let before = self.path.clone();
        let args = [settle(false), settle(true)];
        let (first, mark) = (self.steps.len(), self.risks.len());
        state.put(MARK.into(), Arg::new(Val::Num(mark as f64)));
        // Only an await sees its failure.
        let inner = Cx {
            caught: false,
            ..cx.clone()
        };
        self.callback_on(call, c, this, &args, &inner, Use::Value)?;
        // Nothing that fails after it has settled reaches anybody.
        let at = state.prop(SETTLED).map(|at| at.val);
        let mut settled = self.steps.len();
        if let Some(Val::Num(at)) = at {
            settled = settled.min(first + at as usize);
            let late = matches!(state.prop(DOUBTED), Some(d) if d.truth() == Some(false));
            let risk = self.risks.get(mark).copied().filter(|_| late);
            self.interrupted(settled..self.steps.len(), risk);
            if late {
                self.risks.truncate(mark);
            }
        }
        for step in &mut self.steps[settled..] {
            step.caught |= step.timing.is_none() && step.promises.is_empty();
        }
        for step in &mut self.steps[first..settled] {
            if step.timing.is_none() && !step.caught && step.promises.is_empty() {
                step.promises.insert(id.clone(), Carry::Open);
            }
        }
        // Nobody sees a throw unless the promise is awaited, and even then not
        // if it was settled before.
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined | Use::Returned);
        let mut steps = self.steps[first..].iter();
        let stops = |s: &Step| s.kind == "error" && !s.caught && s.reason != REJECTED;
        let throws = steps.any(stops) || self.risks.len() > mark;
        let can_fail = |s: &Step| s.timing.is_none() && !s.caught && summary::can_fail(&s.kind);
        let safe = !throws && !self.steps[first..].iter().any(can_fail);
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
            Some(Val::Null) => Fate::Never,
            None if failed => Fate::Rejects,
            None if safe && !c.def.takes_arguments() => Fate::Never,
            _ => Fate::Open,
        };
        let throws = failed && state.prop(FATE).is_none();
        let early = throws || state.prop(EARLY).is_some_and(|e| e.truth() == Some(true));
        if early && !c.def.call.is_async() {
            self.settled.insert(id.clone());
        }
        let value = match fate {
            Fate::Fulfills => state.prop(VALUE),
            Fate::Rejects => state.prop(REASON),
            // Something else may settle it.
            Fate::Open => state.prop(VALUE).map(|value| value.join(someday())),
            Fate::Never => None,
        };
        Ok(Arg {
            id,
            ..promise_of(value.unwrap_or_else(someday), fate)
        })
    }

    /// A call of one of the functions that an executor gets.
    pub(super) fn settle_promise(
        &mut self,
        call: &Call<'a>,
        state: &Rc<Shape<'a>>,
        rejects: bool,
        cx: &Cx,
    ) -> Result<()> {
        let region = self.here.region as f64;
        let closed = |at: Arg| {
            matches!(at.val, Val::Bool(true) | Val::Undefined)
                || matches!(at.val, Val::Num(at) if at == region)
        };
        if state.prop(CLOSED).is_some_and(closed) {
            return Ok(());
        }
        // An earlier call may have settled it on some other way.
        let open = state.prop(FATE).is_none();
        let id = state.prop(PROMISE).map(|p| p.id).unwrap_or_default();
        let certain = self.certain(state, cx);
        let depth = self.stack.len() as f64 - 1.0;
        let direct =
            matches!(state.prop(DEPTH), Some(d) if matches!(d.val, Val::Num(d) if d == depth));
        let none = Arg::new(Val::Undefined);
        let mut given = call.arg(0).cloned().unwrap_or(none);
        if !rejects {
            given = self.adopted(call, given, cx)?;
            self.inherits(&given.id, &id, cx);
            self.follows(&[&given.id], &id);
        }
        // It takes over the state of a promise.
        let taken = match &given.val {
            // It has no `then` method, or it would be a promise by now.
            Val::Object(Kind::Literal(shape)) if given.exact && !shape.is_open() => Fate::Fulfills,
            Val::Object(Kind::Instance(_, false, Some(fields)))
                if given.exact && !fields.is_open() =>
            {
                Fate::Fulfills
            }
            _ => given.fate(),
        };
        let waits = !rejects && matches!(given.val, Val::Object(Kind::Promise(..)));
        // A throw before this call rejects the promise instead.
        let doubted = !matches!(state.prop(MARK), Some(m) if matches!(m.val, Val::Num(m) if self.risks.len() as f64 <= m));
        let fate = match taken {
            _ if rejects => Arg::new(Val::Bool(false)),
            Fate::Fulfills | Fate::Never if doubted => Arg::unknown(),
            Fate::Fulfills => Arg::new(Val::Bool(true)),
            Fate::Rejects => Arg::new(Val::Bool(false)),
            Fate::Never => Arg::new(Val::Null),
            Fate::Open => Arg::unknown(),
        };
        if rejects {
            // Whoever awaits the promise sees it. The code here goes on.
            let link = call.link.clone();
            if let Some(step) = self.emit(cx, "error", "proven", REJECTED, link) {
                step.caught = false;
                step.sure &= open;
                step.once &= open;
                step.promises.insert(id, Carry::Open);
            }
        }
        state.write(FATE.into(), fate, certain);
        match rejects || taken == Fate::Rejects {
            true if rejects => state.write(REASON.into(), reason_of(Some(&given)), certain),
            true => state.write(REASON.into(), flat(given), certain),
            false => state.write(VALUE.into(), flat(given), certain),
        }
        let closed = if certain {
            Val::Bool(true)
        } else {
            Val::Num(region)
        };
        state.put(CLOSED.into(), Arg::new(closed));
        if certain && direct {
            let at = self.steps.len() as f64;
            state.put(SETTLED.into(), Arg::new(Val::Num(at)));
            state.put(DOUBTED.into(), Arg::new(Val::Bool(doubted)));
            state.put(EARLY.into(), Arg::new(Val::Bool(!waits)));
        }
        Ok(())
    }

    /// `Promise.try`: the callback runs at once, and its failure rejects.
    pub(super) fn attempted(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let own = format!("{}#{}", call.promise(), self.activation());
        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
        let inner = Cx {
            caught: cx.caught && awaited,
            ..cx.clone()
        };
        let none = Arg::new(Val::Undefined);
        let callback = call.arg(0).unwrap_or(&none);
        let given = call.args.get(1..).unwrap_or_default().to_vec();
        let (first, mark) = (self.steps.len(), self.risks.len());
        let result = self.handler(call, callback, given, &inner)?;
        if !awaited {
            for step in &mut self.steps[first..] {
                if step.timing.is_none() && !step.caught && step.promises.is_empty() {
                    step.promises.insert(own.clone(), Carry::Open);
                }
            }
            let risk = self.risks.get(mark).copied();
            self.interrupted(first..self.steps.len(), risk);
            self.risks.truncate(mark);
        }
        let (given, ended) = match result {
            Some((given, None)) => (self.adopted(call, given, &inner)?, None),
            Some(known) => known,
            None => {
                let link = call.link.clone();
                if let Some(step) = self.emit(&inner, "error", "inferred", REJECTED, link) {
                    step.promises.insert(own.clone(), Carry::Open);
                }
                (Arg::unknown(), Some(Fate::Rejects))
            }
        };
        self.inherits(&given.id, &own, cx);
        self.follows(&[&given.id], &own);
        let fate = ended.unwrap_or_else(|| given.fate().doubted());
        Ok(Arg {
            id: own,
            ..promise_of(given, fate)
        })
    }

    /// How `Promise.all` and its relatives settle for a list, and with what. The
    /// new promise takes over what those of the list fail with.
    pub(super) fn settled_list(
        &mut self,
        call: &Call<'a>,
        path: &str,
        id: &str,
        cx: &Cx,
    ) -> Result<(Fate, Option<Arg<'a>>)> {
        if matches!(path, "Promise.all" | "Promise.allSettled") {
            let list = call.arg(0).and_then(Arg::items);
            let list = list.map(|items| items.entries()).unwrap_or_default();
            let ids: Vec<_> = list.iter().map(|(_, a)| a.id.as_str()).collect();
            self.follows(&ids, id);
        }
        let Some(items) = call.arg(0).and_then(|list| self.every_item(list)) else {
            return Ok((Fate::Open, None));
        };
        let items = items.into_iter().map(|item| self.adopted(call, item, cx));
        let items = items.collect::<Result<Vec<_>>>()?;
        let any = |fate| items.iter().any(|item| item.fate() == fate);
        // The first one that has settled already wins a race.
        let instant = |item: &Arg| match &item.val {
            Val::Object(Kind::Promise(_, Fate::Fulfills)) if item.id.is_empty() => true,
            Val::Object(Kind::Promise(_, Fate::Fulfills | Fate::Rejects)) => {
                self.settled.contains(&item.id)
            }
            _ => item.constant(),
        };
        let wins = match path {
            "Promise.race" => items.iter().position(instant),
            _ => None,
        };
        // None of those before it ever settles.
        let silent = |at: &usize| items[..*at].iter().all(|item| item.fate() == Fate::Never);
        let winner = wins.filter(silent).map(|at| items[at].clone());
        let fulfills = path == "Promise.any" && any(Fate::Fulfills);
        for (i, item) in items.iter().enumerate() {
            // Nobody sees such a failure any more.
            let consumed = fulfills || wins.is_some_and(|first| first < i);
            match consumed || path == "Promise.allSettled" {
                true => self.handled(&item.id, true, cx),
                false => self.inherits(&item.id, id, cx),
            }
        }
        if path == "Promise.any" && items.is_empty() {
            // Nothing but the empty list itself fails.
            let link = call.link.clone();
            if let Some(step) = self.emit(cx, "error", "proven", REJECTED, link) {
                step.caught = false;
                step.promises.insert(id.to_owned(), Carry::Open);
            }
            self.settled.insert(id.to_owned());
        }
        let all = |known: &[Fate]| items.iter().all(|item| known.contains(&item.fate()));
        use Fate::{Fulfills, Never, Open, Rejects};
        let fate = match path {
            "Promise.all" if any(Rejects) => Rejects,
            "Promise.all" if all(&[Fulfills]) => Fulfills,
            "Promise.all" if all(&[Fulfills, Never]) => Never,
            // No failure of its list reaches it.
            "Promise.allSettled" if any(Never) => Never,
            "Promise.allSettled" => Fulfills,
            "Promise.any" if any(Fulfills) => Fulfills,
            "Promise.any" if all(&[Rejects]) => Rejects,
            "Promise.any" if all(&[Rejects, Never]) => Never,
            "Promise.race" if winner.is_some() => winner.as_ref().map_or(Open, Arg::fate),
            // A list without promises that settle leaves it open for good.
            "Promise.race" if all(&[Never]) => Never,
            "Promise.race" if all(&[Fulfills, Never]) => Fulfills,
            "Promise.race" if all(&[Rejects, Never]) => Rejects,
            _ => Open,
        };
        let may_win = |item: &&Arg| matches!(item.fate(), Fulfills | Open);
        let value = match path {
            // The reason of the only one that rejects.
            "Promise.all" if fate == Rejects => {
                let mut failed = items
                    .iter()
                    .filter(|item| !matches!(item.fate(), Fulfills | Never));
                let first = failed.next().filter(|_| failed.next().is_none());
                first.cloned().map(flat)
            }
            "Promise.all" => {
                let list = self.shape();
                for item in &items {
                    self.hold(&list, &flat(item.clone()));
                }
                Some(Arg::object(Kind::Array(list), id.into(), Home::Local))
            }
            "Promise.allSettled" => {
                let list = self.shape();
                for (i, item) in items.iter().enumerate() {
                    let entry = self.settled_entry(item, format!("{id}[{i}]"));
                    self.hold(&list, &entry);
                }
                Some(Arg::object(Kind::Array(list), id.into(), Home::Local))
            }
            "Promise.race" if winner.is_some() => winner.map(flat),
            "Promise.any" | "Promise.race" if matches!(fate, Fulfills | Open) => {
                let several = items.iter().filter(may_win).count() > 1;
                let known = items.iter().filter(may_win).cloned().map(flat);
                known.reduce(Arg::join).map(|mut value| {
                    if several {
                        value.fresh.insert(format!("{MAYBE}which promise wins"));
                    }
                    value
                })
            }
            _ => None,
        };
        Ok((fate, value))
    }

    /// What `Promise.allSettled` tells about one promise.
    fn settled_entry(&mut self, item: &Arg<'a>, id: String) -> Arg<'a> {
        let entry = self.shape();
        let value = flat(item.clone());
        let text = |text: &str| Arg::new(Val::Str(text.into()));
        match item.fate() {
            Fate::Rejects => {
                entry.put("status".into(), text("rejected"));
                self.define(&entry, "reason".into(), value);
            }
            Fate::Fulfills => {
                entry.put("status".into(), text("fulfilled"));
                self.define(&entry, "value".into(), value);
            }
            _ => {
                entry.put("status".into(), Arg::unknown());
                self.define(&entry, "value".into(), value.join(Arg::new(Val::Undefined)));
                entry.put("reason".into(), Arg::unknown());
                entry.doubt("value");
                entry.doubt("reason");
            }
        }
        Arg::object(Kind::Literal(entry), id, Home::Local)
    }
}

/// Calling the value always throws.
pub(super) fn never_callable(value: &Arg) -> bool {
    match &value.val {
        Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_) | Val::Str(_) => true,
        Val::Object(Kind::Literal(_) | Kind::Array(_) | Kind::Map(_) | Kind::Set(_)) => {
            value.exact && value.home == Home::Local
        }
        _ => false,
    }
}

/// What a promise rejects with. It does not wait for a promise.
pub(super) fn reason_of<'a>(given: Option<&Arg<'a>>) -> Arg<'a> {
    match given {
        None => Arg::new(Val::Undefined),
        Some(value) if matches!(value.val, Val::Object(Kind::Promise(..))) => Arg::unknown(),
        Some(value) => value.clone(),
    }
}

/// Anything else than a function would be ignored.
fn certainly_callable(value: &Arg) -> bool {
    match &value.val {
        Val::Func(_) | Val::Object(Kind::External(..) | Kind::Settle(..)) => true,
        Val::Any(all) => !all.open && value.present,
        _ => value.home == Home::Global || value.present && value.callable(),
    }
}

/// What a promise fulfills with that other code settles.
fn someday<'a>() -> Arg<'a> {
    Arg {
        home: Home::Unknown,
        ..Arg::unknown()
    }
}

/// What a promise settles with, which is never another promise. What selects
/// the promise decides about it as well.
pub(super) fn flat(value: Arg) -> Arg {
    let Val::Object(Kind::Promise(inner, _)) = &value.val else {
        return value;
    };
    let mut out = (**inner).clone();
    out.fresh.extend(value.fresh);
    out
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
