//! Where control goes on: branches, loops, switches, labels and failures.
use super::{walk::condition, *};

/// A way to leave the code that is walked.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Exit {
    Return,
    Throw,
    /// Leaves the nearest loop or switch.
    Break,
    /// Leaves the round of the nearest loop.
    Skip,
    /// Leaves the statement with the label at this offset, or its round.
    Jump(u32, bool),
}
impl Exit {
    fn jumps(&self) -> bool {
        !matches!(self, Exit::Return | Exit::Throw)
    }
}

/// Reachability of the next statement in the current activation.
#[derive(Clone, Default)]
pub(super) struct Path {
    /// Nothing after this point runs.
    pub dead: bool,
    /// How branches left. The construct that catches an exit removes it.
    exits: BTreeSet<Exit>,
    /// A branch left before without a failure, so the rest may not run.
    partial: bool,
    /// Conditions under which no branch has left.
    pub after: Vec<Guard>,
    /// An earlier exit is not covered by `after`.
    pub vague: bool,
    /// What decided that this branch runs.
    fresh: BTreeSet<String>,
    /// What decided about earlier returns.
    returned: BTreeSet<String>,
    /// What decided about leaving loops, switches and labels early.
    skipped: BTreeSet<String>,
}
impl Path {
    /// The walk of a function that runs because of these sources.
    pub fn under(fresh: BTreeSet<String>) -> Self {
        Self {
            fresh,
            ..Self::default()
        }
    }
    pub fn sure(&self) -> bool {
        !self.partial
    }
    pub fn leave(&mut self, exit: Exit) {
        self.dead = true;
        self.exits.insert(exit);
    }
    /// Some way through the code leaves it without a failure.
    fn leaves(&self) -> bool {
        self.exits.iter().any(|e| *e != Exit::Throw)
    }
    /// Every way through the code ends in a failure or never ends.
    pub fn fails(&self) -> bool {
        self.dead && !self.leaves()
    }
    /// What decides that a write happens here.
    pub fn written(&self) -> BTreeSet<String> {
        self.fresh.union(&self.skipped).cloned().collect()
    }
    /// What decides that a return happens here.
    pub fn control(&self) -> BTreeSet<String> {
        self.written().union(&self.returned).cloned().collect()
    }
    /// Go on after a construct that catches these exits. True if there were any.
    fn catch(&mut self, before: &Self, caught: impl Fn(&Exit) -> bool) -> bool {
        let count = self.exits.len();
        self.exits.retain(|e| !caught(e));
        if self.exits.len() == count {
            return false;
        }
        let left = self.leaves();
        self.dead = false;
        self.after.clone_from(&before.after);
        self.partial = before.partial || left;
        self.vague = before.vague || left;
        self.settle(before);
        true
    }
    /// Without an open jump nothing after the construct depends on it.
    fn settle(&mut self, before: &Self) {
        if !self.exits.iter().any(Exit::jumps) {
            self.skipped.clone_from(&before.skipped);
        }
    }
}

/// What the condition of a loop tells about its rounds.
#[derive(Default)]
pub(super) struct Round {
    /// Offset of the loop.
    at: u32,
    /// The body runs at least once.
    first: bool,
    /// The condition never becomes false.
    endless: bool,
    /// What the number of rounds depends on.
    fresh: BTreeSet<String>,
}

pub(super) struct Label {
    name: String,
    /// Offset of the labeled statement and of the statement without labels.
    at: u32,
    body: u32,
}

/// The member of a group of repeated steps, instead of a position in a list.
pub(super) const ROUND: usize = usize::MAX;
/// Members of the group that a handler or a finalizer forms with its block.
pub(super) const TRIED: usize = usize::MAX - 1;
const FINAL: usize = usize::MAX - 2;
/// Members of the group that the rest of a stored promise forms with the code
/// that goes on without waiting for it.
pub(super) const LATE: usize = usize::MAX - 3;
pub(super) const MEANWHILE: usize = usize::MAX - 4;
/// The same before that code first gave way to it.
pub(super) const AHEAD: usize = usize::MAX - 5;
/// What runs before anybody sees that a promise has failed. The steps of the
/// promise are ahead of it.
pub(super) const UNSEEN: usize = usize::MAX - 6;

impl<'a> Engine<'a, '_, '_> {
    /// Run one alternative and return the reachability at its end. The sources
    /// decide whether it runs.
    pub(super) fn arm(
        &mut self,
        before: &Path,
        fresh: &BTreeSet<String>,
        run: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Path> {
        let mut start = Path {
            exits: BTreeSet::new(),
            ..before.clone()
        };
        start.fresh.extend(fresh.iter().cloned());
        let saved = std::mem::replace(&mut self.path, start);
        let here = self.here;
        self.here.region = self.activation();
        let result = run(self);
        self.here.region = match self.here.era == here.era {
            true => here.region,
            // Nothing after a suspension is in one piece with what was before.
            false => self.activation(),
        };
        result?;
        Ok(std::mem::replace(&mut self.path, saved))
    }

    /// The way neither ends nor fails. Something in it could still throw if one
    /// of its steps can.
    pub(super) fn stuck(&self, end: &Path, step: usize, risk: usize) -> bool {
        let fails = |s: &Step| s.timing.is_none() && summary::can_fail(&s.kind);
        end.fails()
            && end.exits.is_empty()
            && self.risks.len() <= risk
            && !self.steps[step.min(self.steps.len())..].iter().any(fails)
    }

    /// How the walked function ends if no way through it returns.
    pub(super) fn ends(&mut self) -> Option<Fate> {
        self.path.fails().then(|| {
            let end = self.path.clone();
            match self.stuck(&end, 0, 0) {
                true => Fate::Never,
                false => Fate::Rejects,
            }
        })
    }

    /// Nothing follows if every alternative since a step has ended.
    pub(super) fn end_all(&mut self, ends: &[Path], step: usize, risk: usize) {
        if ends.iter().all(Path::fails) {
            match ends.iter().all(|end| self.stuck(end, step, risk)) {
                true => self.path.dead = true,
                false => self.path.leave(Exit::Throw),
            }
        }
    }

    /// Go on with the end of the only alternative.
    fn adopt(&mut self, mut end: Path) {
        let before = std::mem::take(&mut self.path);
        end.exits.extend(before.exits);
        end.fresh = before.fresh;
        self.path = end;
    }

    /// Go on after two alternatives. `self.path` is still the state before them.
    pub(super) fn merge(&mut self, a: Path, b: Path, guards: Option<[Guard; 2]>) {
        let before = std::mem::take(&mut self.path);
        let mut next = match (a.dead, b.dead) {
            (true, false) => b.clone(),
            (false, true) => a.clone(),
            _ => Path {
                dead: a.dead,
                partial: a.partial || b.partial,
                after: before.after.clone(),
                vague: [&a, &b]
                    .iter()
                    .any(|p| p.vague || p.after.len() > before.after.len()),
                ..Path::default()
            },
        };
        if a.dead != b.dead {
            let gone = if a.dead { &a } else { &b };
            // A branch that throws adds nothing to a call that returns.
            if gone.leaves() {
                next.partial = true;
                let kept = guards.is_some_and(|[yes, no]| {
                    push(&mut next.after, if a.dead { &no } else { &yes })
                });
                next.vague |= !kept;
            }
            if gone.exits.contains(&Exit::Return) {
                next.returned.extend(gone.fresh.iter().cloned());
            }
            if gone.exits.iter().any(Exit::jumps) {
                next.skipped.extend(gone.fresh.iter().cloned());
            }
        }
        for p in [&a, &b] {
            next.exits.extend(&p.exits);
            next.returned.extend(p.returned.iter().cloned());
            next.skipped.extend(p.skipped.iter().cloned());
        }
        next.exits.extend(before.exits);
        next.fresh = before.fresh;
        self.path = next;
    }

    pub(super) fn labeled(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a LabeledStatement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let at = s.span.start;
        let mut body = &s.body;
        while let Statement::LabeledStatement(inner) = body {
            body = &inner.body;
        }
        self.labels.push(Label {
            name: s.label.name.to_string(),
            at,
            body: body.span().start,
        });
        let before = self.path.clone();
        let end = self.arm(&before, &BTreeSet::new(), |e| e.statement(f, &s.body, cx));
        self.labels.pop();
        let mut end = end?;
        end.catch(&before, |e| matches!(e, Exit::Jump(to, _) if *to == at));
        self.adopt(end);
        Ok(())
    }

    pub(super) fn jump(&mut self, label: Option<&LabelIdentifier>, again: bool) {
        let exit = match label {
            None if again => Exit::Skip,
            None => Exit::Break,
            Some(label) => {
                let known = self.labels.iter().rev();
                let mut known = known.filter(|l| l.name == label.name.as_str());
                match known.next() {
                    Some(label) => Exit::Jump(label.at, again),
                    None => return,
                }
            }
        };
        self.path.leave(exit);
    }

    /// The exit goes on with the next round of the loop at this offset.
    fn next_round(&self, exit: &Exit, at: u32) -> bool {
        match exit {
            Exit::Skip => true,
            Exit::Jump(to, true) => self.labels.iter().any(|l| l.at == *to && l.body == at),
            _ => false,
        }
    }

    pub(super) fn choose(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a IfStatement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let test = self.expr(f, &s.test, cx)?;
        let guard = condition(&f.unit, &s.test);
        match test.truth() {
            Some(true) => {
                if let Some(other) = &s.alternate {
                    self.prune(f, other.span(), &s.test, true)
                }
                self.statement(f, &s.consequent, cx)
            }
            Some(false) => {
                self.prune(f, s.consequent.span(), &s.test, false);
                match &s.alternate {
                    Some(other) => self.statement(f, other, cx),
                    None => Ok(()),
                }
            }
            None => {
                let before = self.path.clone();
                let fresh = test.sources();
                let binds = self.snapshot(f);
                let [taken, other] = self.decision(&guard);
                let yes = self.arm(&before, &fresh, |e| {
                    e.statement(f, &s.consequent, &cx.under(taken.clone()))
                })?;
                let middle = self.swap(f, binds);
                let no = self.arm(&before, &fresh, |e| match &s.alternate {
                    Some(s) => e.statement(f, s, &cx.under(other.clone())),
                    None => Ok(()),
                })?;
                // An alternative that leaves cannot change later bindings.
                self.join(f, middle, yes.dead, no.dead);
                self.merge(yes, no, Some([taken, other]));
                Ok(())
            }
        }
    }

    pub(super) fn r#loop(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a Statement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let at = s.span().start;
        match s {
            Statement::ForStatement(s) => {
                match &s.init {
                    Some(ForStatementInit::VariableDeclaration(d)) => self.declare(f, d, cx)?,
                    Some(init) => {
                        self.expr(f, init.to_expression(), cx)?;
                    }
                    None => {}
                }
                let round = match &s.test {
                    Some(test) => self.loop_test(f, test, &s.body, cx, at)?,
                    None => Some(Round {
                        at,
                        first: true,
                        endless: true,
                        ..Round::default()
                    }),
                };
                let Some(round) = round else { return Ok(()) };
                self.repeat(f, cx, round, |e, cx| {
                    let before = e.path.clone();
                    let mut end =
                        e.arm(&before, &BTreeSet::new(), |e| e.statement(f, &s.body, cx))?;
                    // Continue goes on with the update. Break does not.
                    end.catch(&before, |exit| e.next_round(exit, at));
                    e.adopt(end);
                    if let (Some(update), false) = (&s.update, e.path.dead) {
                        e.expr(f, update, &cx.guarded(""))?;
                    }
                    Ok(())
                })
            }
            Statement::WhileStatement(s) => {
                let Some(round) = self.loop_test(f, &s.test, &s.body, cx, at)? else {
                    return Ok(());
                };
                self.repeat(f, cx, round, |e, cx| e.statement(f, &s.body, cx))
            }
            Statement::DoWhileStatement(s) => {
                let round = Round {
                    at,
                    first: true,
                    endless: invariant(&f.unit, &s.test)
                        && self.quietly(|e| e.expr(f, &s.test, cx))?.truth() == Some(true),
                    ..Round::default()
                };
                self.repeat(f, cx, round, |e, cx| {
                    let before = e.path.clone();
                    let mut end =
                        e.arm(&before, &BTreeSet::new(), |e| e.statement(f, &s.body, cx))?;
                    end.catch(&before, |exit| e.next_round(exit, at));
                    e.adopt(end);
                    if !e.path.dead {
                        e.expr(f, &s.test, cx)?;
                    }
                    Ok(())
                })
            }
            Statement::ForOfStatement(s) => {
                let right = self.expr(f, &s.right, cx)?;
                if s.r#await {
                    let link = self.link(&f.unit, s.right.span());
                    self.emit(cx, "await", "proven", "for await", link);
                    self.give_way(self.steps.len());
                    self.suspend();
                }
                if self.absent(f, &right, s.right.span(), cx) {
                    return Ok(());
                }
                if self.vacant(&right) {
                    return Ok(());
                }
                let item = self.element(&right, None);
                self.each(
                    f,
                    &s.left,
                    (&right, item, false),
                    (&s.body, s.r#await),
                    cx,
                    at,
                )
            }
            Statement::ForInStatement(s) => {
                let right = self.expr(f, &s.right, cx)?;
                self.each(
                    f,
                    &s.left,
                    (&right, Arg::unknown(), true),
                    (&s.body, false),
                    cx,
                    at,
                )
            }
            _ => Ok(()),
        }
    }

    fn each(
        &mut self,
        f: &Rc<Frame<'a>>,
        left: &'a ForStatementLeft<'a>,
        (list, item, keys): (&Arg<'a>, Arg<'a>, bool),
        (body, waits): (&'a Statement<'a>, bool),
        cx: &Cx,
        at: u32,
    ) -> Result<()> {
        let mut all = match keys {
            // The list itself is no list of its keys.
            true => vec![],
            false => self.every_item(list).unwrap_or_default(),
        };
        let round = Round {
            at,
            // Nothing has changed a known list yet.
            first: !all.is_empty(),
            fresh: list.sources(),
            ..Round::default()
        };
        // The items of a plain list can be promises. No round gets past one that
        // does not fulfill.
        let ends = |a: &Arg| matches!(a.fate(), Fate::Rejects | Fate::Never);
        let end = all.iter().position(ends).filter(|_| waits);
        all.truncate(end.map_or(all.len(), |end| end + 1));
        let reached = &all[..end.unwrap_or(all.len())];
        let reached = reached.iter().cloned().reduce(Arg::join);
        self.repeat(f, cx, round, |e, cx| {
            let mut item = item;
            if waits {
                e.arrives(all.first().unwrap_or(&item), cx.caught);
                if e.path.dead {
                    return Ok(());
                }
                item = promise::flat(reached.unwrap_or(item));
            }
            match left {
                ForStatementLeft::VariableDeclaration(d) => {
                    if let Some(d) = d.declarations.first() {
                        e.bind(f, &d.id, Some(item), cx)?
                    }
                }
                _ => e.assign(f, left.to_assignment_target(), item, "mutation.assign", cx)?,
            }
            if !waits || all.len() < 2 {
                return e.statement(f, body, cx);
            }
            let before = e.path.clone();
            let mut end = e.arm(&before, &BTreeSet::new(), |e| e.statement(f, body, cx))?;
            end.catch(&before, |exit| e.next_round(exit, at));
            // Nobody takes what is behind the round that ends the loop.
            let early = end.leaves();
            e.adopt(end);
            for item in all[1..].iter().filter(|_| !(early && cx.caught)) {
                if !e.path.dead {
                    e.arrives(item, cx.caught);
                }
            }
            match all.last().map(Arg::fate) {
                _ if e.path.dead => {}
                Some(Fate::Rejects) => e.path.leave(Exit::Throw),
                Some(Fate::Never) => e.path.dead = true,
                _ => {}
            }
            Ok(())
        })
    }

    /// A loop waits for this item of its list.
    fn arrives(&mut self, item: &Arg<'a>, caught: bool) {
        if matches!(item.val, Val::Object(Kind::Promise(..))) {
            self.waited(&item.id);
            self.handled(&item.id, caught);
        }
        match item.fate() {
            Fate::Rejects => self.path.leave(Exit::Throw),
            Fate::Never => self.path.dead = true,
            Fate::Open => self.risk(),
            Fate::Fulfills => {}
        }
    }

    /// The condition of a loop. It runs once more than the body. None if the
    /// body never runs.
    fn loop_test(
        &mut self,
        f: &Rc<Frame<'a>>,
        test: &'a Expression<'a>,
        body: &'a Statement<'a>,
        cx: &Cx,
        at: u32,
    ) -> Result<Option<Round>> {
        let first = self.steps.len();
        let value = self.expr(f, test, cx)?;
        let known = value.truth();
        if known == Some(false) {
            self.prune(f, body.span(), test, false);
            return Ok(None);
        }
        for step in &mut self.steps[first..] {
            step.many = true;
        }
        Ok(Some(Round {
            at,
            first: known == Some(true),
            // The body can change what the first test has seen.
            endless: known == Some(true) && invariant(&f.unit, test),
            fresh: value.sources(),
        }))
    }

    fn repeat(
        &mut self,
        f: &Rc<Frame<'a>>,
        cx: &Cx,
        round: Round,
        run: impl FnOnce(&mut Self, &Cx) -> Result<()>,
    ) -> Result<()> {
        if self.path.dead {
            return Ok(());
        }
        let before = self.path.clone();
        let binds = self.snapshot(f);
        let first = self.steps.len();
        let mut end =
            self.again(|e| e.arm(&before, &round.fresh, |e| run(e, &cx.repeated(round.first))))?;
        self.grouped(first, ROUND);
        let inside = self.swap(f, binds);
        self.join(f, inside, false, false);
        let breaks = end.exits.remove(&Exit::Break);
        let count = end.exits.len();
        end.exits.retain(|e| !self.next_round(e, round.at));
        let finishes = !end.dead || end.exits.len() < count;
        let left = end.leaves();
        if left {
            end.returned.extend(round.fresh);
        }
        end.dead = !(breaks || !round.endless && (finishes || !round.first));
        end.partial = before.partial || left;
        end.vague = before.vague || left;
        end.after.clone_from(&before.after);
        end.settle(&before);
        self.adopt(end);
        Ok(())
    }

    /// The steps since `first` belong to one group. A failure in one member
    /// says nothing about the progress of the others.
    pub(super) fn grouped(&mut self, first: usize, member: usize) {
        let group = self.activation();
        for step in &mut self.steps[first..] {
            step.groups.push((group, member));
        }
    }

    pub(super) fn switch(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a SwitchStatement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let subject = self.expr(f, &s.discriminant, cx)?;
        let name = compact(f.unit.slice(s.discriminant.span()), 40);
        // Tests run in order until one matches.
        let mut labels = vec![];
        let mut chosen = None;
        // No test behind this case runs, although an earlier one may match.
        let mut last = None;
        let mut decided = true;
        let mut open = cx.clone();
        // The way into each case. A later test only runs if it did not match.
        let mut entries: Vec<Option<Path>> = vec![None; s.cases.len()];
        for (i, case) in s.cases.iter().enumerate() {
            let Some(test) = &case.test else {
                labels.push(format!("{name} matches no case"));
                continue;
            };
            labels.push(format!(
                "{name} === {}",
                compact(f.unit.slice(test.span()), 40)
            ));
            if chosen.is_some() || last.is_some() {
                continue;
            }
            let value = self.expr(f, test, &open)?;
            entries[i] = Some(self.path.clone());
            match expr::binary(BinaryOperator::StrictEquality, &subject, &value) {
                Val::Bool(true) if decided => chosen = Some(i),
                Val::Bool(true) => last = Some(i),
                Val::Bool(false) => {}
                _ => {
                    decided = false;
                    open = cx.guarded(format!("{name} matches no earlier case"));
                }
            }
        }
        let other = s.cases.iter().position(|c| c.test.is_none());
        let complete = other.is_some() || last.is_some();
        if decided && chosen.is_none() {
            chosen = other;
            if chosen.is_none() {
                return Ok(());
            }
        }
        let unmatched = self.path.clone();
        // Cases that fall into each other form one alternative.
        let mut groups: Vec<Vec<usize>> = vec![vec![]];
        for (i, case) in s.cases.iter().enumerate() {
            groups.last_mut().unwrap().push(i);
            if case.consequent.iter().any(leaves) {
                groups.push(vec![]);
            }
        }
        groups.retain(|g| !g.is_empty());
        // The others are only reached from the case before them.
        let direct = |i: usize| match (chosen, last) {
            (Some(chosen), _) => i == chosen,
            (_, Some(last)) => i <= last && s.cases[i].test.is_some(),
            _ => true,
        };
        groups.retain(|g| g.iter().any(|i| direct(*i)));
        let at = (f.id > 0).then_some((f.id, s.span.start));
        let of = if complete { groups.len() } else { 0 };
        let mut ends = vec![];
        for (branch, group) in groups.iter().enumerate() {
            let start = group.iter().position(|i| direct(*i)).unwrap_or(0);
            let filled = group
                .iter()
                .filter(|i| !s.cases[**i].consequent.is_empty())
                .count();
            let ways = group[start..].iter().filter(|i| direct(**i));
            let mut ways = ways.map(|i| entries[*i].as_ref().unwrap_or(&unmatched));
            let Some(before) = ways.find(|way| !way.dead) else {
                continue;
            };
            let binds = self.snapshot(f);
            let mut end = self.arm(before, &subject.sources(), |e| {
                let mut entered: Vec<&str> = vec![];
                for (nth, &i) in group[start..].iter().enumerate() {
                    if direct(i) {
                        entered.push(&labels[i]);
                    }
                    if direct(i) && nth > 0 {
                        e.enter_case(f, entries[i].as_ref().unwrap_or(&unmatched), &binds);
                    }
                    if chosen.is_some() {
                        e.block(f, &s.cases[i].consequent, cx)?;
                        continue;
                    }
                    let mut inner = cx.under(Guard {
                        text: compact(&entered.join(" || "), 120),
                        at,
                        branch,
                        of,
                    });
                    // An earlier entry of the group may be the one taken.
                    inner.once &= filled < 2;
                    e.block(f, &s.cases[i].consequent, &inner)?;
                }
                Ok(())
            })?;
            // A break ends the switch only.
            end.catch(before, |e| *e == Exit::Break);
            if chosen.is_none() {
                let after = self.swap(f, binds);
                self.join(f, after, end.dead, false);
            }
            ends.push(end);
        }
        if unmatched.dead || !(complete || chosen.is_some()) || ends.is_empty() {
            ends.push(unmatched.clone());
        }
        let before = entries.into_iter().flatten().next().unwrap_or(unmatched);
        self.path = before.clone();
        let mut ends = ends.into_iter();
        self.adopt(ends.next().unwrap());
        for end in ends {
            let all = std::mem::replace(&mut self.path, before.clone());
            self.merge(all, end, None);
        }
        Ok(())
    }

    /// The next case of a group runs after the one before it, or because its
    /// own test matched.
    fn enter_case(&mut self, f: &Rc<Frame<'a>>, entry: &Path, binds: &HashMap<SymbolId, Arg<'a>>) {
        let direct = Path {
            exits: BTreeSet::new(),
            fresh: self.path.fresh.clone(),
            ..entry.clone()
        };
        let before = std::mem::take(&mut self.path);
        let now = self.swap(f, binds.clone());
        self.join(f, now, before.dead, direct.dead);
        self.path = Path {
            exits: BTreeSet::new(),
            ..direct.clone()
        };
        self.merge(before, direct, None);
    }

    pub(super) fn attempt(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a TryStatement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let before = self.path.clone();
        let line = f.unit.line(s.span.start);
        let handler = s.handler.as_ref();
        let handler = handler.filter(|_| fallible(&f.unit, s.block.span));
        let doubt = BTreeSet::from([format!("{MAYBE}the outcome of the try at line {line}")]);
        let doubt = handler.map_or_else(BTreeSet::new, |_| doubt);
        let inner = Cx {
            caught: cx.caught || handler.is_some(),
            ..cx.clone()
        };
        let first = self.steps.len();
        let given = f.returns.borrow().len();
        let mark = self.risks.len();
        let mut tried = self.arm(&before, &doubt, |e| e.block(f, &s.block.body, &inner))?;
        if self.stuck(&tried, first, mark) {
            // Neither the handler nor the finalizer ever runs.
            self.adopt(tried);
            return Ok(());
        }
        if let Some(handler) = handler {
            let middle = self.steps.len();
            let risks = self.risks.split_off(mark);
            let failed = tried.fails();
            let caught = self.arm(&before, &doubt, |e| {
                let cx = if failed {
                    cx.clone()
                } else {
                    cx.guarded(format!("try at line {line} failed"))
                };
                if let Some(p) = &handler.param {
                    e.bind(f, &p.pattern, Some(Arg::unknown()), &cx)?;
                }
                e.block(f, &handler.body.body, &cx)
            })?;
            self.follow(first..middle, risks.first().copied());
            if caught.fails() && !failed {
                // It only throws again. Whoever returns has passed the block.
                for step in &mut self.steps[first..middle] {
                    step.caught &= cx.caught;
                }
                drop(self.risks.splice(mark..mark, risks));
            } else {
                self.interrupted(first..middle, risks.first().copied());
            }
            tried.exits.remove(&Exit::Throw);
            if failed {
                self.adopt(caught);
            } else {
                self.merge(tried, caught, None);
            }
        } else {
            self.adopt(tried);
        }
        if let Some(last) = &s.finalizer {
            let pending = f.returns.borrow().len();
            let steps = self.steps.len();
            let risk = self.risks.get(mark).copied();
            let done = self.arm(&before, &BTreeSet::new(), |e| e.block(f, &last.body, cx))?;
            self.follow(first..steps, risk);
            if done.leaves() && fallible(&f.unit, s.block.span) {
                // It goes on after a failure as well.
                self.interrupted(first..steps, risk);
                for step in &mut self.steps[first..steps] {
                    let here = step.timing.is_none() && !step.unhandled();
                    step.caught |= done.dead && here;
                }
            }
            if done.dead {
                // It replaces whatever the block was about to return.
                f.returns.borrow_mut().drain(given..pending);
                self.path = before;
                self.adopt(done);
            } else {
                self.path.partial |= done.partial;
                self.path.vague |= done.vague || done.leaves();
                self.path.exits.extend(done.exits);
                self.path.returned.extend(done.returned);
                self.path.skipped.extend(done.skipped);
            }
        }
        Ok(())
    }

    /// Inside a block whose failure does not end the call only the first
    /// fallible step is certain, and only if nothing before it can throw.
    pub(super) fn interrupted(&mut self, block: std::ops::Range<usize>, risk: Option<usize>) {
        for i in self.unfinished(block, risk) {
            let step = &mut self.steps[i];
            (step.sure, step.once) = (false, false);
        }
    }

    /// What follows a block here also runs if the block did not get to its end.
    fn follow(&mut self, block: std::ops::Range<usize>, risk: Option<usize>) {
        let group = self.activation();
        let next = block.end;
        for i in self.unfinished(block, risk) {
            self.steps[i].groups.push((group, TRIED));
        }
        for step in &mut self.steps[next..] {
            step.groups.push((group, FINAL));
        }
    }

    /// Steps of a block that a failure of the block can leave out.
    fn unfinished(&self, block: std::ops::Range<usize>, risk: Option<usize>) -> Vec<usize> {
        let mut seen: Vec<usize> = vec![];
        let mut out = vec![];
        for i in block {
            let step = &self.steps[i];
            // The calls of a promise list do not stop each other.
            let stops =
                |s: &usize| summary::overlap(&self.steps[*s], step) != Some(summary::TOGETHER);
            let stopped = risk.is_some_and(|r| r <= i) || seen.iter().any(stops);
            if !step.local() && step.kind != "read" {
                seen.push(i);
            }
            if stopped {
                out.push(i);
            }
        }
        out
    }
}

/// No round of a loop can change the value of the expression.
fn invariant(unit: &Unit, e: &Expression) -> bool {
    unit.sem.nodes().iter().all(|n| {
        let safe = match n.kind() {
            AstKind::IdentifierReference(id) => {
                unit.symbol(id).is_some_and(|symbol| !unit.mutated(symbol))
            }
            AstKind::BooleanLiteral(_)
            | AstKind::NumericLiteral(_)
            | AstKind::StringLiteral(_)
            | AstKind::NullLiteral(_)
            | AstKind::UnaryExpression(_)
            | AstKind::BinaryExpression(_)
            | AstKind::LogicalExpression(_)
            | AstKind::ParenthesizedExpression(_) => true,
            _ => false,
        };
        safe || !e.span().contains_inclusive(n.kind().span())
    })
}

/// Whether anything in the code can throw. Reading a property can, because its
/// object may be absent.
fn fallible(unit: &Unit, code: Span) -> bool {
    unit.sem.nodes().iter().any(|n| {
        let inside = code.contains_inclusive(n.kind().span());
        let safe = match n.kind() {
            AstKind::IdentifierReference(id) => unit.symbol(id).is_some() || id.name == "undefined",
            AstKind::UnaryExpression(u) => {
                matches!(
                    u.operator,
                    UnaryOperator::LogicalNot | UnaryOperator::Typeof
                )
            }
            AstKind::BinaryExpression(b) => b.operator.is_equality(),
            AstKind::BlockStatement(_)
            | AstKind::ExpressionStatement(_)
            | AstKind::ReturnStatement(_)
            | AstKind::BreakStatement(_)
            | AstKind::ContinueStatement(_)
            | AstKind::EmptyStatement(_)
            | AstKind::IfStatement(_)
            | AstKind::BooleanLiteral(_)
            | AstKind::NullLiteral(_)
            | AstKind::NumericLiteral(_)
            | AstKind::StringLiteral(_)
            | AstKind::LogicalExpression(_)
            | AstKind::ConditionalExpression(_)
            | AstKind::ParenthesizedExpression(_) => true,
            _ => false,
        };
        inside && !safe
    })
}

/// Control never reaches the statement after this one.
fn leaves(s: &Statement) -> bool {
    match s {
        Statement::BreakStatement(_)
        | Statement::ContinueStatement(_)
        | Statement::ReturnStatement(_)
        | Statement::ThrowStatement(_) => true,
        Statement::BlockStatement(b) => b.body.iter().any(leaves),
        Statement::IfStatement(s) => {
            leaves(&s.consequent) && s.alternate.as_ref().is_some_and(leaves)
        }
        _ => false,
    }
}
