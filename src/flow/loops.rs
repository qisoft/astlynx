//! Loops: how often a round runs and what the next one starts with.
use super::{
    control::{Exit, ROUND},
    walk::Use,
    *,
};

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

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn r#loop(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a Statement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let Statement::ForStatement(s) = s {
            match &s.init {
                Some(ForStatementInit::VariableDeclaration(d)) => self.declare(f, d, cx)?,
                Some(init) => {
                    self.expr(f, init.to_expression(), cx)?;
                }
                None => {}
            }
        }
        self.carry_over(f, s, cx)?;
        self.rounds(f, s, cx)
    }

    /// A round starts with what the one before has left. Names that hold code
    /// or objects get everything that the loop can put there.
    fn carry_over(&mut self, f: &Rc<Frame<'a>>, s: &'a Statement<'a>, cx: &Cx) -> Result<()> {
        const PASSES: usize = 3;
        if self.path.dead {
            return Ok(());
        }
        let holds = |a: &Arg| match &a.val {
            Val::Object(kind) => !matches!(kind, Kind::Unknown | Kind::Builtin | Kind::Promise(..)),
            other => matches!(other, Val::Func(_) | Val::Any(_) | Val::Class(_)),
        };
        let binds = f.binds.borrow();
        // An empty one can get its first function in a round.
        let empty = |a: &Arg| matches!(a.val, Val::Undefined | Val::Null | Val::Unknown);
        let names = binds.iter().filter(|(id, a)| {
            f.unit.mutated(**id)
                && match holds(a) {
                    true => f.unit.written_in(**id, s.span()),
                    false => empty(a) && gets_object(&f.unit, **id, s.span()),
                }
        });
        let mut names: Vec<_> = names.map(|(id, _)| *id).collect();
        drop(binds);
        if names.is_empty() {
            return Ok(());
        }
        for pass in 0..PASSES {
            // Loops around this one take several passes as well.
            if self.silent > 1 {
                break;
            }
            let count = f.returns.borrow().len();
            let start = self.snapshot(f);
            let walked = self.quietly(|e| e.rounds(f, s, cx));
            f.returns.borrow_mut().truncate(count);
            let mut after = self.swap(f, start.clone());
            walked?;
            let mut grows = false;
            names.retain(|id| {
                let code = |all: &HashMap<_, Arg<'a>>| all.get(id).is_some_and(holds);
                code(&start) || code(&after)
            });
            for id in &names {
                let (Some(old), Some(new)) = (start.get(id), after.remove(id)) else {
                    continue;
                };
                let next = old.clone().join(new);
                grows |= match (&old.val, &next.val) {
                    (Val::Func(_), Val::Func(_)) => false,
                    (Val::Any(a), Val::Any(b)) => {
                        (a.functions.len(), a.open) != (b.functions.len(), b.open)
                    }
                    // Each pass creates objects of its own.
                    (Val::Object(_), Val::Object(_)) => pass == 0 && !old.identical(&next),
                    _ => true,
                };
                f.set(*id, next);
            }
            if !grows {
                return Ok(());
            }
        }
        for id in names {
            let Some((_, value)) = f.find(id) else {
                continue;
            };
            let name = f.unit.sem.scoping().symbol_name(id).to_owned();
            let home = value.home;
            f.set(id, value.join(Arg::stored(name, home)));
        }
        Ok(())
    }

    fn rounds(&mut self, f: &Rc<Frame<'a>>, s: &'a Statement<'a>, cx: &Cx) -> Result<()> {
        let at = s.span().start;
        match s {
            Statement::ForStatement(s) => {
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
        let given = all.clone();
        if waits {
            // An object with a `then` method settles like a promise.
            let settled = |e: &mut Self| {
                let all = all.iter().cloned();
                let all = all.map(|item| e.awaited(f, item, left.span(), Use::Awaited, cx));
                all.collect::<Result<Vec<_>>>()
            };
            all = self.quietly(settled)?;
        }
        // The items of a plain list can be promises. No round gets past one that
        // does not fulfill.
        let ends = |a: &Arg| matches!(a.fate(), Fate::Rejects | Fate::Never);
        let end = all.iter().position(ends).filter(|_| waits);
        all.truncate(end.map_or(all.len(), |end| end + 1));
        let reached = &all[..end.unwrap_or(all.len())];
        let mut reached = reached.to_vec();
        if waits {
            reached = reached.into_iter().map(promise::flat).collect();
        }
        let last = self.last_round(f, (left, body), &reached, cx, at)?;
        if let Some((round, _)) = &last {
            all.truncate(round + 1);
            reached.truncate(round + 1);
        }
        let reached = reached.into_iter().reduce(Arg::join);
        let leaves = last.map(|(_, exits)| exits);
        self.repeat(f, cx, round, |e, cx| {
            let mut item = item;
            if waits {
                let first = given.first().unwrap_or(&item).clone();
                item = e.awaited(f, first, left.span(), Use::Awaited, cx)?;
                e.arrives(&item, cx);
                if e.path.dead {
                    return Ok(());
                }
                item = promise::flat(item);
            }
            e.take(f, left, reached.unwrap_or(item), cx)?;
            if !waits || all.len() < 2 {
                e.statement(f, body, cx)?;
                if let Some(exits) = leaves {
                    let mut now = std::mem::take(&mut e.path.exits);
                    now.retain(|exit| !e.next_round(exit, at));
                    now.extend(exits);
                    (e.path.dead, e.path.exits) = (true, now);
                }
                return Ok(());
            }
            let before = e.path.clone();
            let mut end = e.arm(&before, &BTreeSet::new(), |e| e.statement(f, body, cx))?;
            end.catch(&before, |exit| e.next_round(exit, at));
            // Nobody takes what is behind the round that ends the loop.
            let early = end.leaves();
            e.adopt(end);
            let inner = match early {
                true => cx.guarded("no earlier round leaves the loop"),
                false => cx.clone(),
            };
            for item in given[..all.len()].iter().skip(1) {
                if e.path.dead {
                    break;
                }
                let next = |e: &mut Self| {
                    let item = e.awaited(f, item.clone(), left.span(), Use::Awaited, &inner)?;
                    e.arrives(&item, &inner);
                    Ok(item)
                };
                match early {
                    true => e.aside(&BTreeSet::new(), next)?,
                    false => next(e)?,
                };
            }
            if let Some(exits) = leaves.filter(|_| !e.path.dead) {
                e.path.dead = true;
                e.path.exits.extend(exits);
                return Ok(());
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

    /// The variable of a loop gets an item.
    fn take(
        &mut self,
        f: &Rc<Frame<'a>>,
        left: &'a ForStatementLeft<'a>,
        item: Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        match left {
            ForStatementLeft::VariableDeclaration(d) => match d.declarations.first() {
                Some(d) => self.bind(f, &d.id, Some(item), cx),
                None => Ok(()),
            },
            _ => self.assign(f, left.to_assignment_target(), item, "mutation.assign", cx),
        }
    }

    /// The first round over known items that always leaves the loop, and how.
    fn last_round(
        &mut self,
        f: &Rc<Frame<'a>>,
        (left, body): (&'a ForStatementLeft<'a>, &'a Statement<'a>),
        items: &[Arg<'a>],
        cx: &Cx,
        at: u32,
    ) -> Result<Option<(usize, BTreeSet<Exit>)>> {
        /// Later rounds are not looked at one by one.
        const ROUNDS: usize = 8;
        let exits = |kind: &AstKind| {
            matches!(
                kind,
                AstKind::ReturnStatement(_)
                    | AstKind::BreakStatement(_)
                    | AstKind::ThrowStatement(_)
                    | AstKind::ContinueStatement(_)
            )
        };
        let mut nodes = f.unit.sem.nodes().iter().map(|n| n.kind());
        let exits = nodes.any(|k| exits(&k) && body.span().contains_inclusive(k.span()));
        if self.path.dead || self.silent > 1 || !exits {
            return Ok(None);
        }
        for (round, item) in items.iter().enumerate().take(ROUNDS) {
            let count = f.returns.borrow().len();
            let binds = self.snapshot(f);
            let walked = self.quietly(|e| {
                e.again(|e| {
                    let before = e.path.clone();
                    e.arm(&before, &BTreeSet::new(), |e| {
                        e.take(f, left, item.clone(), cx)?;
                        e.statement(f, body, cx)
                    })
                })
            });
            f.returns.borrow_mut().truncate(count);
            self.swap(f, binds);
            let end = walked?;
            if end.dead && !end.exits.iter().any(|exit| self.next_round(exit, at)) {
                return Ok(Some((round, end.exits)));
            }
        }
        Ok(None)
    }

    /// A loop waits for this item of its list.
    fn arrives(&mut self, item: &Arg<'a>, cx: &Cx) {
        if matches!(item.val, Val::Object(Kind::Promise(..))) {
            self.waited(&item.id);
            self.handled(&item.id, cx.caught, cx);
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
}

/// The code here can assign a function or an object to the name.
fn gets_object(unit: &Unit, id: SymbolId, part: Span) -> bool {
    let mut uses = unit.sem.scoping().get_resolved_references(id);
    uses.any(|r| {
        let AstKind::AssignmentExpression(a) = unwrap_parent(unit, r.node_id()).1 else {
            return false;
        };
        let right = a.right.get_inner_expression();
        let plain = right.is_literal()
            || matches!(
                right,
                Expression::BinaryExpression(_)
                    | Expression::UnaryExpression(_)
                    | Expression::UpdateExpression(_)
                    | Expression::TemplateLiteral(_)
            );
        r.is_write() && !a.operator.is_arithmetic() && !plain && part.contains_inclusive(a.span)
    })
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
