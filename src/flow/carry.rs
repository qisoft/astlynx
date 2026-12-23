//! What the code around knows of a promise: who waits for it, who sees its
//! failure and what runs in the meantime.
use super::*;

/// Something that a call does with a promise it got from the code around.
#[derive(Clone)]
pub(super) enum Touch {
    /// It waits for the promise.
    Waited(String),
    /// It sees the failure. The flags tell whether it ends there and whether no
    /// way through the call avoids that.
    Handled(String, bool, bool),
    /// Another promise takes over how the first one settles.
    Inherits(String, String, bool),
    Follows(String, String),
}

/// How the code around uses the promise of a call.
pub(super) struct Taken<'s> {
    /// Its names inside and outside of the call. Without a name outside the
    /// code waits for it at once.
    pub inside: &'s str,
    pub outside: &'s str,
    /// A rejection becomes a result.
    pub settled: bool,
}

/// What decides whether some code runs, to compare it with a step.
pub(super) struct Reached {
    guards: Vec<Guard>,
    /// The round of a loop that may have none.
    round: Option<usize>,
}
impl Reached {
    /// The code runs whenever the step did.
    fn with(&self, step: &Step) -> bool {
        self.guards.iter().all(|g| step.guards.contains(g))
            && self.round.is_none_or(|era| era == step.era)
    }
    fn always(&self) -> bool {
        self.guards.is_empty() && self.round.is_none()
    }
}

impl<'a> Engine<'a, '_, '_> {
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

    /// What decides that the walk is here.
    pub(super) fn reached(&self, cx: &Cx) -> Reached {
        let guards = cx.guards.iter().chain(&self.path.after);
        Reached {
            guards: guards.cloned().collect(),
            round: (cx.many && !cx.sure).then_some(self.here.era),
        }
    }

    /// Whoever called this code may have created the promise.
    fn touch(&mut self, touch: Touch) {
        if self.touches.len() < MAX_STEPS {
            self.touches.push((self.steps.len(), touch));
        }
    }

    /// Repeat for the promises here what a call has done with them.
    pub(super) fn touched(&mut self, touch: &Touch, to: &Taken, cx: &Cx) {
        let waits = to.outside.is_empty();
        let here = self.reached(cx);
        let name = |id: &str| if id == to.inside { to.outside } else { id }.to_owned();
        match touch {
            Touch::Waited(id) if waits => self.waited(id),
            Touch::Waited(id) => self.follows(&[id], to.outside),
            Touch::Follows(from, into) => match name(into) {
                into if into.is_empty() => self.waited(from),
                into => self.follows(&[from], &into),
            },
            Touch::Handled(id, true, always) => self.handled_if(id, true, &here, *always),
            // Its failure is one of the call.
            Touch::Handled(id, false, always) => {
                self.passes(id, to.outside, to, &here, *always, cx)
            }
            Touch::Inherits(from, into, always) => {
                self.passes(from, &name(into), to, &here, *always, cx)
            }
        }
    }

    fn passes(
        &mut self,
        from: &str,
        into: &str,
        to: &Taken,
        here: &Reached,
        always: bool,
        cx: &Cx,
    ) {
        match into.is_empty() {
            true => self.handled_if(from, to.settled || cx.caught, here, always),
            false => self.inherits_if(from, into, here, always),
        }
    }

    /// Whoever waits for one of these promises, or for the new one, waits for
    /// the same steps.
    pub(super) fn follows(&mut self, given: &[&str], id: &str) {
        for from in given.iter().filter(|from| !from.is_empty()) {
            self.touch(Touch::Follows((*from).to_owned(), id.to_owned()));
        }
        for p in &mut self.pending {
            if p.promises.iter().any(|p| given.contains(&&**p)) {
                p.promises.push(id.to_owned());
            }
        }
    }

    /// The new promise takes over the failures of another one.
    pub(super) fn inherits(&mut self, given: &str, id: &str, cx: &Cx) {
        let here = self.reached(cx);
        self.inherits_if(given, id, &here, true);
    }

    fn inherits_if(&mut self, given: &str, id: &str, here: &Reached, always: bool) {
        if given.is_empty() {
            return;
        }
        let all = always && here.always();
        self.touch(Touch::Inherits(given.to_owned(), id.to_owned(), all));
        for step in &mut self.steps {
            let taken = always && here.with(step);
            let Some(carry) = step.promises.get_mut(given) else {
                continue;
            };
            let next = match carry {
                Carry::Inside => Carry::Inside,
                other => {
                    if taken {
                        *other = Carry::Taken;
                    }
                    Carry::Open
                }
            };
            step.promises.insert(id.to_owned(), next);
            step.caught &= !step.unhandled();
        }
    }

    /// Note which steps have run while these promises were pending.
    pub(super) fn meanwhile(&mut self, over: impl Fn(&Pending) -> bool) {
        for p in self.pending.iter().filter(|p| over(p)) {
            let since = p.since.min(self.steps.len());
            for (i, step) in self.steps.iter_mut().enumerate().skip(since) {
                if step.groups.contains(&(p.group, control::LATE)) {
                    // It waited for the same promise.
                    continue;
                }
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
            self.touch(Touch::Waited(id.to_owned()));
            let settles = |p: &Pending| p.promises.iter().any(|p| p == id);
            self.meanwhile(settles);
            self.pending.retain(|p| !settles(p));
        }
    }

    /// Steps of these promises that others run after.
    pub(super) fn awaited_groups(&self, id: &str) -> Vec<usize> {
        let of = |p: &&Pending| p.promises.iter().any(|p| p == id);
        self.pending.iter().filter(of).map(|p| p.group).collect()
    }

    /// Somebody waits for the promise and sees its failure. The flag tells that
    /// it ends there. Whoever waits for the promise once more sees it again.
    pub(super) fn handled(&mut self, id: &str, caught: bool, cx: &Cx) {
        let here = self.reached(cx);
        self.handled_if(id, caught, &here, true);
    }

    fn handled_if(&mut self, id: &str, caught: bool, here: &Reached, always: bool) {
        if id.is_empty() {
            return;
        }
        let all = always && here.always();
        self.touch(Touch::Handled(id.to_owned(), caught, all));
        if !caught {
            self.surfaces(id);
        }
        for step in &mut self.steps {
            let taken = always && here.with(step);
            match step.promises.get_mut(id) {
                None | Some(Carry::Inside) => continue,
                // Another way through the code leaves it alone.
                Some(_) if caught && !taken => continue,
                Some(carry) => *carry = Carry::Taken,
            }
            if !caught {
                step.promises.clear();
            }
            step.caught = caught && !step.unhandled();
        }
    }

    /// The failure of a promise ends the code around only from here on. What ran
    /// since then is done as well.
    pub(super) fn surfaces(&mut self, id: &str) {
        let own = |s: &Step| s.promises.contains_key(id);
        let fails = |s: &Step| {
            let carry = s.promises.get(id);
            carry.is_some_and(|c| *c != Carry::Inside) && summary::can_fail(&s.kind)
        };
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
}
