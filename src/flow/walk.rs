//! Statements in evaluation order.
use super::*;

/// How the value of an expression is used.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Use {
    Value,
    Awaited,
    Discarded,
}

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn body(
        &mut self,
        f: &Rc<Frame<'a>>,
        call: &Callable<'a>,
        body: &'a FunctionBody<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let Callable::Arrow(arrow) = call {
            if arrow.expression {
                if let Some(Statement::ExpressionStatement(s)) = body.statements.first() {
                    let value = self.expr(f, &s.expression, cx)?;
                    f.returns.borrow_mut().push(value);
                }
                return Ok(());
            }
        }
        self.block(f, &body.statements, cx)
    }

    pub(super) fn block(
        &mut self,
        f: &Rc<Frame<'a>>,
        statements: &'a [Statement<'a>],
        cx: &Cx,
    ) -> Result<()> {
        // Function declarations exist before the first statement runs. They
        // also replace a parameter with the same name.
        for s in statements {
            if let Statement::FunctionDeclaration(func) = s {
                let (Some(id), Some(_)) = (&func.id, &func.body) else {
                    continue;
                };
                let Some(symbol) = id.symbol_id.get() else {
                    continue;
                };
                let name = id.name.to_string();
                let value =
                    self.closure(f, Callable::Function(func), name, id.span.start, func.span);
                f.binds.borrow_mut().insert(symbol, value);
            }
        }
        for s in statements {
            if self.path.dead.is_some() {
                break;
            }
            self.statement(f, s, cx)?;
        }
        Ok(())
    }

    /// Run one alternative and return the reachability at its end.
    pub(super) fn arm(
        &mut self,
        before: &Path,
        run: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Path> {
        let saved = std::mem::replace(&mut self.path, before.clone());
        run(self)?;
        Ok(std::mem::replace(&mut self.path, saved))
    }

    fn merge(&mut self, a: Path, b: Path, guards: Option<[Guard; 2]>) {
        let partial = |x: &Path, y: &Path| match (x.dead, y.dead) {
            (Some(Exit::Return), None) => (true, false),
            (Some(Exit::Break), None) => (false, true),
            _ => (false, false),
        };
        let (r1, b1) = partial(&a, &b);
        let (r2, b2) = partial(&b, &a);
        let mut next = Path {
            dead: match (a.dead, b.dead) {
                (Some(Exit::Throw), Some(Exit::Throw)) => Some(Exit::Throw),
                (Some(Exit::Break), Some(_)) | (Some(_), Some(Exit::Break)) => Some(Exit::Break),
                (Some(_), Some(_)) => Some(Exit::Return),
                _ => None,
            },
            returned: a.returned || b.returned || r1 || r2,
            broken: a.broken || b.broken || b1 || b2,
            shaky: a.shaky || b.shaky,
            after: self.path.after.clone(),
            vague: a.vague
                || b.vague
                || a.dead.is_none() && a.after.len() > self.path.after.len()
                || b.dead.is_none() && b.after.len() > self.path.after.len(),
        };
        // A branch that throws adds nothing to a call that returns normally.
        let left = |p: &Path| matches!(p.dead, Some(Exit::Return | Exit::Break));
        if next.dead.is_none() && (left(&a) || left(&b)) {
            let kept = match guards {
                Some([yes, no]) => push(&mut next.after, if left(&a) { &no } else { &yes }),
                None => false,
            };
            next.vague |= !kept;
        }
        self.path = next;
    }

    fn statement(&mut self, f: &Rc<Frame<'a>>, s: &'a Statement<'a>, cx: &Cx) -> Result<()> {
        match s {
            Statement::BlockStatement(b) => self.block(f, &b.body, cx)?,
            Statement::ExpressionStatement(s) => {
                self.used(f, &s.expression, cx, Use::Discarded)?;
            }
            Statement::VariableDeclaration(d) => self.declare(f, d, cx)?,
            Statement::IfStatement(s) => {
                let test = self.expr(f, &s.test, cx)?;
                let guard = condition(&f.unit, &s.test);
                match test.truth() {
                    Some(true) => {
                        if let Some(other) = &s.alternate {
                            self.prune(f, other.span(), &s.test, true)
                        }
                        self.statement(f, &s.consequent, cx)?
                    }
                    Some(false) => {
                        self.prune(f, s.consequent.span(), &s.test, false);
                        if let Some(other) = &s.alternate {
                            self.statement(f, other, cx)?
                        }
                    }
                    None => {
                        let before = self.path.clone();
                        let binds = self.snapshot(f);
                        let [taken, other] = decision(f, s.test.span(), &guard);
                        let yes = self.arm(&before, |e| {
                            e.statement(f, &s.consequent, &cx.under(taken.clone()))
                        })?;
                        let middle = self.swap(f, binds);
                        let no = self.arm(&before, |e| match &s.alternate {
                            Some(s) => e.statement(f, s, &cx.under(other.clone())),
                            None => Ok(()),
                        })?;
                        // An alternative that leaves cannot change later bindings.
                        self.join(f, middle, yes.dead.is_some(), no.dead.is_some());
                        self.merge(yes, no, Some([taken, other]));
                    }
                }
            }
            Statement::ReturnStatement(s) => {
                let value = match &s.argument {
                    Some(e) => self.expr(f, e, cx)?,
                    None => Arg::new(Val::Undefined),
                };
                if self.path.dead.is_none() {
                    f.returns.borrow_mut().push(value);
                    self.path.dead = Some(Exit::Return);
                }
            }
            Statement::ThrowStatement(s) => {
                self.expr(f, &s.argument, cx)?;
                let link = self.link(&f.unit, s.span);
                self.emit(cx, "error", "proven", "explicit throw", link);
                if self.path.dead.is_none() {
                    self.path.dead = Some(Exit::Throw);
                }
            }
            Statement::TryStatement(s) => self.attempt(f, s, cx)?,
            Statement::ForStatement(s) => {
                match &s.init {
                    Some(ForStatementInit::VariableDeclaration(d)) => self.declare(f, d, cx)?,
                    Some(init) => {
                        self.expr(f, init.to_expression(), cx)?;
                    }
                    None => {}
                }
                let endless = match &s.test {
                    Some(test) => self.expr(f, test, cx)?.truth() == Some(true),
                    None => true,
                };
                self.repeat(f, cx, endless, |e, cx| {
                    e.statement(f, &s.body, cx)?;
                    if let Some(update) = &s.update {
                        e.expr(f, update, &cx.guarded(""))?;
                    }
                    Ok(())
                })?;
            }
            Statement::WhileStatement(s) => {
                let endless = self.expr(f, &s.test, cx)?.truth() == Some(true);
                self.repeat(f, cx, endless, |e, cx| {
                    e.statement(f, &s.body, cx)?;
                    // The test runs again after each round. Record it once.
                    Ok(())
                })?;
            }
            Statement::DoWhileStatement(s) => {
                let before = self.path.clone();
                self.statement(f, &s.body, &cx.repeated(true))?;
                if self.path.dead == Some(Exit::Break) {
                    self.path.dead = None;
                }
                self.path.broken = before.broken;
                self.expr(f, &s.test, cx)?;
            }
            Statement::ForOfStatement(s) => {
                let right = self.expr(f, &s.right, cx)?;
                if s.r#await {
                    let link = self.link(&f.unit, s.right.span());
                    self.emit(cx, "await", "proven", "for await", link);
                }
                self.each(f, &s.left, right.part("[]"), &s.body, cx)?;
            }
            Statement::ForInStatement(s) => {
                self.expr(f, &s.right, cx)?;
                self.each(f, &s.left, Arg::unknown(), &s.body, cx)?;
            }
            Statement::SwitchStatement(s) => {
                self.expr(f, &s.discriminant, cx)?;
                let before = self.path.clone();
                let subject = compact(f.unit.slice(s.discriminant.span()), 40);
                let mut ends = vec![];
                let mut complete = false;
                for case in &s.cases {
                    let guard = match &case.test {
                        Some(t) => {
                            format!("{subject} === {}", compact(f.unit.slice(t.span()), 40))
                        }
                        None => {
                            complete = true;
                            format!("{subject} matches no case")
                        }
                    };
                    ends.push(self.arm(&before, |e| {
                        e.block(f, &case.consequent, &cx.guarded(&guard))
                    })?);
                }
                // An empty case falls through to the next one.
                let filled: Vec<_> = ends
                    .iter()
                    .zip(&s.cases)
                    .filter(|(_, c)| !c.consequent.is_empty())
                    .map(|(e, _)| e)
                    .collect();
                self.path.returned |= filled
                    .iter()
                    .any(|e| e.returned || e.dead == Some(Exit::Return));
                if complete
                    && !filled.is_empty()
                    && filled
                        .iter()
                        .all(|e| matches!(e.dead, Some(Exit::Return | Exit::Throw)))
                {
                    self.path.dead = Some(if filled.iter().all(|e| e.dead == Some(Exit::Throw)) {
                        Exit::Throw
                    } else {
                        Exit::Return
                    });
                    self.path.returned = before.returned;
                } else {
                    self.path.vague |= self.path.returned;
                }
            }
            Statement::BreakStatement(_) | Statement::ContinueStatement(_) => {
                self.path.dead = Some(Exit::Break)
            }
            Statement::LabeledStatement(s) => self.statement(f, &s.body, cx)?,
            Statement::ClassDeclaration(c) => self.class_effects(f, c, cx)?,
            Statement::ExportNamedDeclaration(d) => {
                if let Some(Declaration::VariableDeclaration(d)) = &d.declaration {
                    self.declare(f, d, cx)?
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn attempt(&mut self, f: &Rc<Frame<'a>>, s: &'a TryStatement<'a>, cx: &Cx) -> Result<()> {
        let before = self.path.clone();
        let inner = Cx {
            caught: cx.caught || s.handler.is_some(),
            ..cx.clone()
        };
        let first = self.steps.len();
        let mut tried = self.arm(&before, |e| e.block(f, &s.block.body, &inner))?;
        if let Some(handler) = &s.handler {
            let failed = tried.dead == Some(Exit::Throw);
            let fallible = failed || self.steps.len() > first;
            // Inside the block only the first fallible step is certain.
            let mut seen = false;
            for step in &mut self.steps[first..] {
                if seen && !failed {
                    step.sure = false;
                    step.once = false;
                }
                seen |= !step.local() && step.kind != "read";
            }
            let mut start = before.clone();
            start.returned |= tried.returned;
            let line = f.unit.line(s.span.start);
            let caught = self.arm(&start, |e| {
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
            if failed {
                tried = caught;
            } else if fallible || tried.dead.is_none() {
                let (left, right) = (tried.dead, caught.dead);
                tried.dead = match (left, right) {
                    (Some(a), Some(b)) => Some(if a == b { a } else { Exit::Return }),
                    _ => None,
                };
                if left.is_some() != right.is_some() {
                    tried.vague = true;
                    match left.or(right) {
                        Some(Exit::Return) => tried.returned = true,
                        Some(Exit::Break) => tried.broken = true,
                        _ => {}
                    }
                }
                tried.vague |= caught.vague;
                tried.returned |= caught.returned;
                tried.broken |= caught.broken;
            }
            tried.shaky = before.shaky;
        }
        if let Some(last) = &s.finalizer {
            let done = self.arm(&before, |e| e.block(f, &last.body, cx))?;
            if done.dead.is_some() {
                tried = done;
            }
        }
        self.path = tried;
        Ok(())
    }

    fn repeat(
        &mut self,
        f: &Rc<Frame<'a>>,
        cx: &Cx,
        endless: bool,
        run: impl FnOnce(&mut Self, &Cx) -> Result<()>,
    ) -> Result<()> {
        let before = self.path.clone();
        let binds = self.snapshot(f);
        let mut end = self.arm(&before, |e| run(e, &cx.repeated(endless)))?;
        let inside = self.swap(f, binds);
        self.join(f, inside, false, false);
        let left = matches!(end.dead, Some(Exit::Return | Exit::Throw));
        let breaks = end.broken || end.dead == Some(Exit::Break);
        let exits = end.returned || end.dead == Some(Exit::Return);
        end.returned |= !endless && end.dead == Some(Exit::Return);
        end.vague |= exits;
        end.broken = before.broken;
        end.after = before.after;
        // An endless loop without break only ends by leaving the function.
        end.dead = if endless && !breaks {
            Some(match end.dead {
                Some(Exit::Throw) => Exit::Throw,
                _ => Exit::Return,
            })
        } else if endless && left && !breaks {
            end.dead
        } else {
            None
        };
        self.path = end;
        Ok(())
    }

    fn each(
        &mut self,
        f: &Rc<Frame<'a>>,
        left: &'a ForStatementLeft<'a>,
        item: Arg<'a>,
        body: &'a Statement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        self.repeat(f, cx, false, |e, cx| {
            match left {
                ForStatementLeft::VariableDeclaration(d) => {
                    if let Some(d) = d.declarations.first() {
                        e.bind(f, &d.id, Some(item), cx)?
                    }
                }
                _ => e.assign(f, left.to_assignment_target(), item, "mutation.assign", cx)?,
            }
            e.statement(f, body, cx)
        })
    }

    fn snapshot(&self, f: &Rc<Frame<'a>>) -> HashMap<SymbolId, Arg<'a>> {
        f.binds.borrow().clone()
    }
    fn swap(
        &self,
        f: &Rc<Frame<'a>>,
        binds: HashMap<SymbolId, Arg<'a>>,
    ) -> HashMap<SymbolId, Arg<'a>> {
        f.binds.replace(binds)
    }
    /// Combine the bindings of two alternatives unless one of them left.
    fn join(
        &self,
        f: &Rc<Frame<'a>>,
        first: HashMap<SymbolId, Arg<'a>>,
        first_left: bool,
        second_left: bool,
    ) {
        if first_left {
            return;
        }
        let mut now = f.binds.borrow_mut();
        if second_left {
            *now = first;
            return;
        }
        for (id, arg) in first {
            let next = match now.remove(&id) {
                Some(other) => arg.join(other),
                None => arg,
            };
            now.insert(id, next);
        }
    }

    pub(super) fn prune(
        &mut self,
        f: &Rc<Frame<'a>>,
        span: Span,
        test: &Expression<'a>,
        value: bool,
    ) {
        if self.pruned.len() < 32 {
            let link = self.link(&f.unit, span);
            self.pruned.push(json!({"site":link.json(),"condition":compact(f.unit.slice(test.span()),80),"value":value,"owner":link.owner}));
        }
    }

    fn declare(
        &mut self,
        f: &Rc<Frame<'a>>,
        d: &'a VariableDeclaration<'a>,
        cx: &Cx,
    ) -> Result<()> {
        for d in &d.declarations {
            let value = match &d.init {
                Some(init) => Some(self.expr(f, init, cx)?),
                None => None,
            };
            if d.init.is_some() || d.kind != VariableDeclarationKind::Var {
                self.bind(f, &d.id, value, cx)?;
            }
        }
        Ok(())
    }

    /// Bind a pattern. None stands for an omitted value.
    pub(super) fn bind(
        &mut self,
        f: &Rc<Frame<'a>>,
        pattern: &'a BindingPattern<'a>,
        value: Option<Arg<'a>>,
        cx: &Cx,
    ) -> Result<()> {
        match &pattern.kind {
            BindingPatternKind::BindingIdentifier(id) => {
                let Some(symbol) = id.symbol_id.get() else {
                    return Ok(());
                };
                let mut arg = value.unwrap_or_else(|| Arg::new(Val::Undefined));
                if matches!(arg.val, Val::Unknown) {
                    if let Some(kind) = pattern
                        .type_annotation
                        .as_ref()
                        .map(|t| self.type_kind(&f.unit, &t.type_annotation))
                    {
                        if !matches!(kind, Kind::Unknown) {
                            arg.val = Val::Object(kind);
                        }
                    }
                }
                if f.unit.mutated(symbol) && !f.unit.settled(symbol) {
                    // Later writes or loop rounds may change it.
                    arg.exact = false;
                    if !matches!(arg.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
                        arg.val = Val::Unknown;
                    }
                }
                f.binds.borrow_mut().insert(symbol, arg);
            }
            BindingPatternKind::AssignmentPattern(p) => {
                let value = value.unwrap_or_else(|| Arg::new(Val::Undefined));
                let result = match value.missing() {
                    Some(false) => value,
                    Some(true) => self.expr(f, &p.right, cx)?,
                    None => {
                        let name = compact(f.unit.slice(p.left.span()), 60);
                        let other =
                            self.expr(f, &p.right, &cx.guarded(format!("{name} === undefined")))?;
                        // Keep the identity of the parameter for reports.
                        let id = (value.id.clone(), value.home);
                        let mut both = value.join(other);
                        if !id.0.is_empty() && matches!(both.val, Val::Unknown) {
                            (both.id, both.home) = id;
                        }
                        both
                    }
                };
                self.bind(f, &p.left, Some(result), cx)?;
            }
            BindingPatternKind::ObjectPattern(p) => {
                let value = value.unwrap_or_else(Arg::unknown);
                for item in &p.properties {
                    let key = f.unit.key(&item.key);
                    let part = self.member(&value, &key);
                    self.bind(f, &item.value, Some(part), cx)?;
                }
                if let Some(rest) = &p.rest {
                    self.bind(f, &rest.argument, Some(value.part("…")), cx)?;
                }
            }
            BindingPatternKind::ArrayPattern(p) => {
                let value = value.unwrap_or_else(Arg::unknown);
                for item in p.elements.iter().flatten() {
                    self.bind(f, item, Some(value.part("[]")), cx)?;
                }
                if let Some(rest) = &p.rest {
                    self.bind(f, &rest.argument, Some(value.part("[]")), cx)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn parameters(
        &mut self,
        f: &Rc<Frame<'a>>,
        def: &Rc<Def<'a>>,
        args: Option<&[Arg<'a>]>,
        home: Home,
        cx: &Cx,
    ) -> Result<()> {
        let params = def.call.params();
        for (i, p) in params.items.iter().enumerate() {
            let value = match args {
                Some(args) => args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| Arg::new(Val::Undefined)),
                None => {
                    let name = p
                        .pattern
                        .get_binding_identifier()
                        .map_or_else(|| format!("argument {}", i + 1), |id| id.name.to_string());
                    let kind = p
                        .pattern
                        .type_annotation
                        .as_ref()
                        .map_or(Kind::Unknown, |t| {
                            self.type_kind(&f.unit, &t.type_annotation)
                        });
                    Arg::object(kind, name, home)
                }
            };
            self.bind(f, &p.pattern, Some(value), cx)?;
        }
        if let Some(rest) = &params.rest {
            let id = if args.is_some() { "" } else { "arguments" };
            let mut value = Arg::object(
                Kind::Array,
                id.into(),
                if args.is_some() { Home::Local } else { home },
            );
            if let Some(args) = args {
                for a in args.iter().skip(params.items.len()) {
                    value.fresh.extend(a.fresh.iter().cloned());
                }
            }
            self.bind(f, &rest.argument, Some(value), cx)?;
        }
        Ok(())
    }
}

pub(super) fn condition(unit: &Unit, e: &Expression) -> String {
    compact(unit.slice(e.without_parentheses().span()), 90)
}

/// Both sides of one evaluation of a condition.
pub(super) fn decision(f: &Frame, test: Span, text: &str) -> [Guard; 2] {
    let at = (f.id > 0).then_some((f.id, test.start));
    [(text.to_owned(), 0), (negate(text), 1)].map(|(text, branch)| Guard {
        text,
        at,
        branch,
        of: 2,
    })
}

/// The opposite condition. Applying it twice gives the original text.
fn negate(guard: &str) -> String {
    let simple = |g: &str| !g.contains("&&") && !g.contains("||") && !g.contains(['?', '{']);
    if simple(guard) {
        for (a, b) in [
            (" !== ", " === "),
            (" === ", " !== "),
            (" != ", " == "),
            (" == ", " != "),
        ] {
            if guard.matches(a).count() == 1 {
                return guard.replacen(a, b, 1);
            }
        }
        if let Some(rest) = guard
            .strip_prefix('!')
            .filter(|r| !r.starts_with(['(', '!']))
        {
            if !rest.contains(' ') {
                return rest.to_owned();
            }
        }
    }
    if let Some(inner) = guard.strip_prefix("!(").and_then(|g| g.strip_suffix(')')) {
        let mut depth = 0i32;
        let balanced = inner.chars().all(|c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            depth >= 0
        });
        if balanced {
            return inner.to_owned();
        }
    }
    if simple(guard) && !guard.contains(' ') && !guard.starts_with('!') {
        format!("!{guard}")
    } else {
        format!("!({guard})")
    }
}
