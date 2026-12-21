//! Statements and expressions in evaluation order.
use super::{
    calls::Site,
    resolve::Member,
    *,
};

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
    fn arm(&mut self, before: &Path, run: impl FnOnce(&mut Self) -> Result<()>) -> Result<Path> {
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

    fn prune(&mut self, f: &Rc<Frame<'a>>, span: Span, test: &Expression<'a>, value: bool) {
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
                    let name = p.pattern.get_binding_identifier().map_or_else(
                        || format!("argument {}", i + 1),
                        |id| id.name.to_string(),
                    );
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
            let mut value = Arg::object(Kind::Array, id.into(), if args.is_some() { Home::Local } else { home });
            if let Some(args) = args {
                for a in args.iter().skip(params.items.len()) {
                    value.fresh.extend(a.fresh.iter().cloned());
                }
            }
            self.bind(f, &rest.argument, Some(value), cx)?;
        }
        Ok(())
    }

    pub(super) fn expr(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        self.used(f, e, cx, Use::Value)
    }

    fn maybe(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
        guard: Guard,
    ) -> Result<Arg<'a>> {
        let before = self.path.clone();
        let mut value = Arg::unknown();
        let end = self.arm(&before, |engine| {
            value = engine.expr(f, e, &cx.under(guard))?;
            Ok(())
        })?;
        self.path.shaky |= end.shaky;
        Ok(value)
    }

    pub(super) fn used(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        Ok(match e {
            Expression::BooleanLiteral(v) => Arg::new(Val::Bool(v.value)),
            Expression::NullLiteral(_) => Arg::new(Val::Null),
            Expression::NumericLiteral(v) => Arg::new(Val::Num(v.value)),
            Expression::StringLiteral(v) => Arg::new(Val::Str(v.value.to_string())),
            Expression::BigIntLiteral(_) => Arg::unknown(),
            Expression::RegExpLiteral(_) => Arg::new(Val::Object(Kind::Builtin)),
            Expression::TemplateLiteral(t) => {
                if let (true, Some(q)) = (t.expressions.is_empty(), t.quasis.first()) {
                    let text = q.value.cooked.as_ref().unwrap_or(&q.value.raw);
                    return Ok(Arg::new(Val::Str(text.to_string())));
                }
                let mut out = Arg::new(Val::Object(Kind::Builtin));
                let mut text = Some(String::new());
                for (i, q) in t.quasis.iter().enumerate() {
                    if let Some(text) = &mut text {
                        text.push_str(q.value.cooked.as_ref().unwrap_or(&q.value.raw));
                    }
                    let Some(e) = t.expressions.get(i) else { break };
                    let value = self.expr(f, e, cx)?;
                    text = text.and_then(|text| match &value.val {
                        Val::Str(s) => Some(text + s),
                        Val::Num(n) => Some(format!("{text}{n}")),
                        _ => None,
                    });
                    out.fresh.extend(value.fresh);
                }
                if let Some(text) = text {
                    out.val = Val::Str(text);
                }
                out
            }
            Expression::TaggedTemplateExpression(t) => {
                for e in &t.quasi.expressions {
                    self.expr(f, e, cx)?;
                }
                let link = self.link(&f.unit, t.tag.span());
                self.expr(f, &t.tag, cx)?;
                self.emit(cx, "dispatch", "unknown", "tagged template", link);
                Arg::unknown()
            }
            Expression::Identifier(id) => self.identifier(f, id, cx)?,
            Expression::ThisExpression(_) => f.this.clone().unwrap_or_else(|| {
                Arg::object(Kind::Unknown, "this".into(), Home::Receiver)
            }),
            Expression::Super(_) => f.this.clone().unwrap_or_else(Arg::unknown),
            Expression::MetaProperty(_) => {
                Arg::object(Kind::Builtin, "import.meta".into(), Home::Global)
            }
            Expression::ArrayExpression(a) => {
                let mut out = self.fresh_object(f, Kind::Array, a.span, "array");
                for item in &a.elements {
                    match item {
                        ArrayExpressionElement::SpreadElement(s) => {
                            out.fresh.extend(self.expr(f, &s.argument, cx)?.fresh);
                        }
                        ArrayExpressionElement::Elision(_) => {}
                        _ => out
                            .fresh
                            .extend(self.expr(f, item.to_expression(), cx)?.fresh),
                    }
                }
                out
            }
            Expression::ObjectExpression(o) => {
                let mut props = HashMap::new();
                let mut open = false;
                let mut fresh = BTreeSet::new();
                for p in &o.properties {
                    match p {
                        ObjectPropertyKind::SpreadProperty(s) => {
                            open = true;
                            fresh.extend(self.expr(f, &s.argument, cx)?.fresh);
                        }
                        ObjectPropertyKind::ObjectProperty(p) => {
                            if p.computed {
                                open = true;
                                self.expr(f, p.key.to_expression(), cx)?;
                            }
                            let name = f.unit.key(&p.key);
                            let value = match &p.value {
                                Expression::FunctionExpression(func) if p.kind != PropertyKind::Set => {
                                    if p.kind == PropertyKind::Get {
                                        Arg::unknown()
                                    } else {
                                        self.closure(
                                            f,
                                            Callable::Function(func),
                                            name.clone(),
                                            p.key.span().start,
                                            p.span,
                                        )
                                    }
                                }
                                value => self.expr(f, value, cx)?,
                            };
                            fresh.extend(value.fresh.iter().cloned());
                            if !p.computed {
                                props.insert(name, value);
                            }
                        }
                    }
                }
                let mut out = self.fresh_object(
                    f,
                    Kind::Literal(Rc::new(Shape {
                        props: RefCell::new(props),
                        open: Cell::new(open),
                    })),
                    o.span,
                    "object",
                );
                out.fresh = fresh;
                out
            }
            Expression::ArrowFunctionExpression(a) => {
                let name = self.binding_name(&f.unit, a.span);
                let at = name.as_ref().map_or(a.span.start, |n| n.1);
                self.closure(
                    f,
                    Callable::Arrow(a),
                    name.map_or_else(String::new, |n| n.0),
                    at,
                    a.span,
                )
            }
            Expression::FunctionExpression(func) => {
                let name = func
                    .id
                    .as_ref()
                    .map(|id| (id.name.to_string(), id.span.start))
                    .or_else(|| self.binding_name(&f.unit, func.span));
                let at = name.as_ref().map_or(func.span.start, |n| n.1);
                self.closure(
                    f,
                    Callable::Function(func),
                    name.map_or_else(String::new, |n| n.0),
                    at,
                    func.span,
                )
            }
            Expression::ClassExpression(c) => {
                self.class_effects(f, c, cx)?;
                Arg::new(Val::Class(Rc::new(ClassRef {
                    unit: f.unit.clone(),
                    name: c.id.as_ref().map_or_else(String::new, |i| i.name.to_string()),
                    class: c,
                })))
            }
            Expression::AssignmentExpression(a) => {
                let logical = a.operator.is_logical();
                let kind = if a.operator.is_assign() || logical {
                    "mutation.assign"
                } else {
                    "mutation.compound"
                };
                if !a.operator.is_assign() {
                    if let Some(t) = a.left.as_simple_assignment_target() {
                        self.read_target(f, t, cx)?;
                    }
                }
                let inner = if logical {
                    let left = compact(f.unit.slice(a.left.span()), 60);
                    cx.guarded(match a.operator {
                        AssignmentOperator::LogicalAnd => left,
                        AssignmentOperator::LogicalNullish => format!("{left} == null"),
                        _ => format!("!({left})"),
                    })
                } else {
                    cx.clone()
                };
                let value = self.expr(f, &a.right, &inner)?;
                let stored = if a.operator.is_assign() {
                    value.clone()
                } else {
                    let mut v = Arg::unknown();
                    v.fresh = value.fresh.clone();
                    v
                };
                self.assign(f, &a.left, stored, kind, &inner)?;
                value
            }
            Expression::UpdateExpression(u) => {
                self.read_target(f, &u.argument, cx)?;
                self.write_target(f, &u.argument, Arg::unknown(), "mutation.increment", u.span, cx)?;
                Arg::unknown()
            }
            Expression::UnaryExpression(u) => {
                if u.operator == UnaryOperator::Delete {
                    let inner = u.argument.get_inner_expression();
                    if let Some(m) = inner.as_member_expression() {
                        let object = self.expr(f, m.object(), cx)?;
                        if let MemberExpression::ComputedMemberExpression(c) = m {
                            self.expr(f, &c.expression, cx)?;
                        }
                        self.mutation(f, cx, "mutation.delete", u.span, m.span(), &object, member_name(m));
                    }
                    return Ok(Arg::unknown());
                }
                let value = self.used(
                    f,
                    &u.argument,
                    cx,
                    if u.operator == UnaryOperator::Void {
                        Use::Discarded
                    } else {
                        Use::Value
                    },
                )?;
                let mut out = Arg::new(match (u.operator, &value.val) {
                    (UnaryOperator::LogicalNot, _) => {
                        value.truth().map_or(Val::Unknown, |b| Val::Bool(!b))
                    }
                    (UnaryOperator::UnaryNegation, Val::Num(n)) => Val::Num(-n),
                    (UnaryOperator::Void, _) => Val::Undefined,
                    _ => Val::Unknown,
                });
                out.fresh = value.fresh;
                out
            }
            Expression::BinaryExpression(b) => {
                let left = self.expr(f, &b.left, cx)?;
                let right = self.expr(f, &b.right, cx)?;
                let mut out = Arg::new(binary(b.operator, &left, &right));
                out.fresh = left.fresh;
                out.fresh.extend(right.fresh);
                out
            }
            Expression::PrivateInExpression(p) => {
                self.expr(f, &p.right, cx)?;
                Arg::unknown()
            }
            Expression::LogicalExpression(l) => {
                let left = self.expr(f, &l.left, cx)?;
                let known = match l.operator {
                    LogicalOperator::And => left.truth(),
                    LogicalOperator::Or => left.truth().map(|t| !t),
                    LogicalOperator::Coalesce => left.missing().map(|m| {
                        m || matches!(left.val, Val::Null)
                    }),
                };
                match known {
                    Some(false) => left,
                    Some(true) => self.expr(f, &l.right, cx)?,
                    None => {
                        let text = condition(&f.unit, &l.left);
                        let [yes, no] = decision(f, l.left.span(), &text);
                        let guard = match l.operator {
                            LogicalOperator::And => yes,
                            LogicalOperator::Or => no,
                            LogicalOperator::Coalesce => Guard::text(format!("{text} == null")),
                        };
                        let right = self.maybe(f, &l.right, cx, guard)?;
                        left.join(right)
                    }
                }
            }
            Expression::ConditionalExpression(c) => {
                let test = self.expr(f, &c.test, cx)?;
                match test.truth() {
                    Some(true) => {
                        self.prune(f, c.alternate.span(), &c.test, true);
                        self.expr(f, &c.consequent, cx)?
                    }
                    Some(false) => {
                        self.prune(f, c.consequent.span(), &c.test, false);
                        self.expr(f, &c.alternate, cx)?
                    }
                    None => {
                        let guard = condition(&f.unit, &c.test);
                        let [taken, other] = decision(f, c.test.span(), &guard);
                        let yes = self.maybe(f, &c.consequent, cx, taken)?;
                        let no = self.maybe(f, &c.alternate, cx, other)?;
                        yes.join(no)
                    }
                }
            }
            Expression::SequenceExpression(s) => {
                let mut last = Arg::unknown();
                for e in &s.expressions {
                    last = self.expr(f, e, cx)?;
                }
                last
            }
            Expression::ParenthesizedExpression(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::TSAsExpression(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::TSSatisfiesExpression(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::TSTypeAssertion(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::TSNonNullExpression(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::TSInstantiationExpression(p) => self.used(f, &p.expression, cx, usage)?,
            Expression::AwaitExpression(a) => {
                let value = self.used(f, &a.argument, cx, Use::Awaited)?;
                let link = self.link(&f.unit, a.span);
                self.emit(cx, "await", "proven", "suspends", link);
                match value.val {
                    Val::Object(Kind::Promise(inner)) => (*inner).clone(),
                    _ => value,
                }
            }
            Expression::YieldExpression(y) => {
                if let Some(e) = &y.argument {
                    self.expr(f, e, cx)?;
                }
                let link = self.link(&f.unit, y.span);
                self.emit(cx, "await", "proven", "yields", link);
                Arg::unknown()
            }
            Expression::ChainExpression(c) => match &c.expression {
                ChainElement::CallExpression(call) => {
                    self.call(f, Site::call(call), cx, usage)?
                }
                ChainElement::TSNonNullExpression(e) => self.expr(f, &e.expression, cx)?,
                other => self.member_expr(f, other.to_member_expression(), cx)?,
            },
            Expression::CallExpression(c) => {
                self.call(f, Site::call(c), cx, usage)?
            }
            Expression::NewExpression(c) => {
                self.call(f, Site::new(c), cx, usage)?
            }
            Expression::ImportExpression(i) => {
                self.expr(f, &i.source, cx)?;
                let link = self.link(&f.unit, i.span);
                self.emit(cx, "dispatch", "unknown", "dynamic import", link);
                Arg::unknown()
            }
            Expression::JSXElement(j) => {
                self.jsx(f, j, cx)?;
                Arg::unknown()
            }
            Expression::JSXFragment(j) => {
                self.jsx_children(f, &j.children, cx)?;
                Arg::unknown()
            }
            Expression::V8IntrinsicExpression(_) => Arg::unknown(),
            _ => match e.as_member_expression() {
                Some(m) => self.member_expr(f, m, cx)?,
                None => Arg::unknown(),
            },
        })
    }

    fn jsx(&mut self, f: &Rc<Frame<'a>>, j: &'a JSXElement<'a>, cx: &Cx) -> Result<()> {
        for item in &j.opening_element.attributes {
            match item {
                JSXAttributeItem::SpreadAttribute(s) => {
                    self.expr(f, &s.argument, cx)?;
                }
                JSXAttributeItem::Attribute(a) => {
                    if let Some(JSXAttributeValue::ExpressionContainer(c)) = &a.value {
                        if let Some(e) = c.expression.as_expression() {
                            let value = self.expr(f, e, cx)?;
                            self.release(&value, "event_handler", cx, 0)?;
                        }
                    }
                }
            }
        }
        self.jsx_children(f, &j.children, cx)
    }

    fn jsx_children(
        &mut self,
        f: &Rc<Frame<'a>>,
        children: &'a [JSXChild<'a>],
        cx: &Cx,
    ) -> Result<()> {
        for child in children {
            match child {
                JSXChild::Element(e) => self.jsx(f, e, cx)?,
                JSXChild::Fragment(e) => self.jsx_children(f, &e.children, cx)?,
                JSXChild::ExpressionContainer(c) => {
                    if let Some(e) = c.expression.as_expression() {
                        self.expr(f, e, cx)?;
                    }
                }
                JSXChild::Spread(s) => {
                    self.expr(f, &s.expression, cx)?;
                }
                JSXChild::Text(_) => {}
            }
        }
        Ok(())
    }

    /// Only static initializers run with the class itself.
    fn class_effects(&mut self, f: &Rc<Frame<'a>>, c: &'a Class<'a>, cx: &Cx) -> Result<()> {
        for item in &c.body.body {
            match item {
                ClassElement::PropertyDefinition(p) if p.r#static => {
                    if let Some(v) = &p.value {
                        self.expr(f, v, cx)?;
                    }
                }
                ClassElement::StaticBlock(b) => self.block(f, &b.body, cx)?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn fresh_object(
        &self,
        f: &Rc<Frame<'a>>,
        kind: Kind<'a>,
        span: Span,
        label: &str,
    ) -> Arg<'a> {
        let (line, column) = f.unit.pos(span.start);
        let home = if f.module { Home::Module } else { Home::Local };
        let label = self
            .binding_name(&f.unit, span)
            .map_or_else(|| label.to_owned(), |n| n.0);
        Arg::object(kind, format!("{}:{line}:{column}::{label}", f.unit.path), home)
    }

    pub(super) fn closure(
        &self,
        f: &Rc<Frame<'a>>,
        call: Callable<'a>,
        name: String,
        at: u32,
        span: Span,
    ) -> Arg<'a> {
        let this = call.arrow().then(|| f.this.clone()).flatten();
        Arg::new(Val::Func(Rc::new(Closure {
            def: Rc::new(Def {
                unit: f.unit.clone(),
                name,
                at,
                span,
                call,
                class: None,
            }),
            scope: Some(f.clone()),
            this,
            called: Cell::new(false),
        })))
    }

    fn identifier(
        &mut self,
        f: &Rc<Frame<'a>>,
        id: &'a IdentifierReference<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if id.name == "undefined" {
            return Ok(Arg::new(Val::Undefined));
        }
        let Some(symbol) = f.unit.symbol(id) else {
            return Ok(Arg::object(
                Kind::Unknown,
                id.name.to_string(),
                Home::Global,
            ));
        };
        if let Some((_, arg)) = f.find(symbol) {
            return Ok(arg);
        }
        let value = self.symbol(&f.unit.clone(), symbol)?;
        let code = match &value.val {
            // Functions, classes and imports are code, not inputs.
            Val::Func(_) | Val::Class(_) => true,
            Val::Object(Kind::External(..) | Kind::Namespace(_)) => true,
            // The state of a shared instance is read through its members.
            Val::Object(Kind::Instance(..)) => value.exact,
            Val::Object(Kind::Literal(shape)) => {
                let props = shape.props.borrow();
                value.exact
                    && !shape.open.get()
                    && !props.is_empty()
                    && props.values().all(|p| matches!(p.val, Val::Func(_)))
            }
            _ => false,
        };
        if matches!(value.home, Home::Module | Home::Captured) && !code {
            self.input(f, symbol, &value, id.span, cx);
        }
        Ok(value)
    }

    fn input(
        &mut self,
        f: &Rc<Frame<'a>>,
        symbol: SymbolId,
        value: &Arg<'a>,
        span: Span,
        cx: &Cx,
    ) {
        let (unit, symbol) = self
            .imported_symbol(&f.unit, symbol)
            .unwrap_or((f.unit.clone(), symbol));
        let name = unit.sem.scoping().symbol_name(symbol).to_owned();
        let link = self.link(&f.unit, span);
        self.read(
            cx,
            Input {
                id: value.id.clone(),
                name,
                home: value.home,
                site: link,
                source: Source::Symbol(unit, symbol),
            },
        );
    }

    pub(super) fn read(&mut self, cx: &Cx, input: Input<'a>) {
        if self.path.dead.is_some() {
            return;
        }
        let (home, id, link) = (input.home, input.id.clone(), input.site.clone());
        if !self.inputs.iter().any(|i| i.id == id) && self.inputs.len() < 64 {
            self.inputs.push(input);
        }
        if let Some(step) = self.emit(cx, "read", "proven", "nonlocal read", link) {
            step.scope = Some(home);
            step.data.insert("resource".into(), json!(id));
        }
    }

    pub(super) fn member_expr(
        &mut self,
        f: &Rc<Frame<'a>>,
        m: &'a MemberExpression<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let object = self.expr(f, m.object(), cx)?;
        if let MemberExpression::ComputedMemberExpression(c) = m {
            let key = self.expr(f, &c.expression, cx)?;
            if let Val::Str(name) = &key.val {
                return Ok(self.member(&object, name));
            }
            let mut out = match &object.val {
                Val::Object(Kind::Literal(shape)) => self.choices(&object, shape),
                _ => object.part("[]"),
            };
            out.fresh.extend(key.fresh);
            return Ok(out);
        }
        let name = member_name(m).unwrap_or_default();
        self.receiver_read(f, &object, &name, m.span(), cx);
        if let Val::Object(Kind::Instance(class, _)) = &object.val {
            if let Some(Member::Method(def, MethodDefinitionKind::Get)) =
                self.class_member(class, &name, false)
            {
                let link = self.link(&f.unit, m.span());
                return self.enter_call(&def, None, Some(object), &[], link, cx, Use::Value);
            }
        }
        Ok(self.member(&object, &name))
    }

    pub(super) fn receiver_read(
        &mut self,
        f: &Rc<Frame<'a>>,
        object: &Arg<'a>,
        name: &str,
        span: Span,
        cx: &Cx,
    ) {
        let id = format!("{}.{name}", object.id);
        if matches!(id.as_str(), "process.env" | "import.meta.env") {
            return;
        }
        if object.home == Home::Global
            && (matches!(object.id.as_str(), "process.env" | "import.meta.env")
                || matches!(
                    object.id.as_str(),
                    "window" | "document" | "navigator" | "location" | "screen"
                ))
        {
            let site = self.link(&f.unit, span);
            self.read(
                cx,
                Input {
                    name: id.clone(),
                    id,
                    home: Home::Global,
                    site,
                    source: Source::Environment,
                },
            );
            return;
        }
        let Val::Object(Kind::Instance(class, _)) = &object.val else {
            return;
        };
        if object.home == Home::Local
            || summary::nested(&object.id)
            || matches!(self.class_member(class, name, false), Some(Member::Method(..)))
        {
            return;
        }
        let site = self.link(&f.unit, span);
        self.read(
            cx,
            Input {
                name: id.clone(),
                id,
                home: object.home,
                site,
                source: Source::Member(class.clone(), name.into()),
            },
        );
    }

    fn read_target(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a SimpleAssignmentTarget<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = target {
            self.identifier(f, id, cx)?;
        } else if let Some(m) = target.as_member_expression() {
            // Evaluated again by the write. Only the read is recorded here.
            let object = self.quietly(|e| e.expr(f, m.object(), cx))?;
            if let Some(name) = member_name(m) {
                self.receiver_read(f, &object, &name, m.span(), cx);
            }
        }
        Ok(())
    }

    fn assign(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a AssignmentTarget<'a>,
        value: Arg<'a>,
        kind: &str,
        cx: &Cx,
    ) -> Result<()> {
        if let Some(t) = target.as_simple_assignment_target() {
            return self.write_target(f, t, value, kind, target.span(), cx);
        }
        match target {
            AssignmentTarget::ArrayAssignmentTarget(t) => {
                for item in t.elements.iter().flatten() {
                    self.assign_default(f, item, value.part("[]"), kind, cx)?;
                }
                if let Some(rest) = &t.rest {
                    self.assign(f, &rest.target, value.part("[]"), kind, cx)?;
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(t) => {
                for item in &t.properties {
                    match item {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            let part = self.member(&value, &p.binding.name);
                            if let Some(e) = &p.init {
                                let text = format!("{} === undefined", p.binding.name);
                                self.maybe(f, e, cx, Guard::text(text))?;
                            }
                            self.write_name(f, &p.binding, part, kind, p.span, cx);
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            let part = self.member(&value, &f.unit.key(&p.name));
                            self.assign_default(f, &p.binding, part, kind, cx)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn assign_default(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a AssignmentTargetMaybeDefault<'a>,
        value: Arg<'a>,
        kind: &str,
        cx: &Cx,
    ) -> Result<()> {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(t) => {
                let other = self.maybe(f, &t.init, cx, Guard::text("value === undefined"))?;
                self.assign(f, &t.binding, value.join(other), kind, cx)
            }
            _ => self.assign(f, target.to_assignment_target(), value, kind, cx),
        }
    }

    fn write_target(
        &mut self,
        f: &Rc<Frame<'a>>,
        target: &'a SimpleAssignmentTarget<'a>,
        value: Arg<'a>,
        kind: &str,
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = target {
            self.write_name(f, id, value, kind, span, cx);
            return Ok(());
        }
        let member = target.as_member_expression().or_else(|| {
            target
                .get_expression()
                .and_then(|e| e.get_inner_expression().as_member_expression())
        });
        let Some(m) = member else { return Ok(()) };
        let object = self.expr(f, m.object(), cx)?;
        if let MemberExpression::ComputedMemberExpression(c) = m {
            self.expr(f, &c.expression, cx)?;
        }
        let name = member_name(m);
        if let (Val::Object(Kind::Literal(shape)), None) = (&object.val, &name) {
            shape.open.set(true);
        }
        if let (Val::Object(Kind::Literal(shape)), Some(name)) = (&object.val, &name) {
            let mut props = shape.props.borrow_mut();
            let next = match props.remove(name) {
                Some(old) => old.join(value.clone()),
                None => value.clone(),
            };
            props.insert(name.clone(), next);
        }
        if let (Val::Object(Kind::Instance(class, _)), Some(name)) = (&object.val, &name) {
            if let Some(Member::Method(def, _)) = self.class_member(class, name, true) {
                let link = self.link(&f.unit, span);
                self.enter_call(&def, None, Some(object), &[value], link, cx, Use::Discarded)?;
                return Ok(());
            }
        }
        // A callback stored on a surviving object runs later.
        if object.home != Home::Local {
            self.release(&value, "stored_callback", cx, 0)?;
        }
        self.mutation(f, cx, kind, span, m.span(), &object, name);
        Ok(())
    }

    fn write_name(
        &mut self,
        f: &Rc<Frame<'a>>,
        id: &IdentifierReference<'a>,
        value: Arg<'a>,
        kind: &str,
        span: Span,
        cx: &Cx,
    ) {
        let home = match f.unit.symbol(id) {
            None => Home::Global,
            Some(symbol) => {
                if let Some((frame, old)) = f.find(symbol) {
                    let mut next = value;
                    let plain = Rc::ptr_eq(&frame, f) && cx.sure && !cx.many;
                    if !plain {
                        next = old.join(next);
                    }
                    if !plain || !f.unit.settled(symbol) {
                        next.exact = false;
                        if !matches!(next.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
                            next.val = Val::Unknown;
                        }
                    }
                    frame.binds.borrow_mut().insert(symbol, next);
                    if frame.active.get() && matches!(cx.timing, None | Some("iteration")) {
                        Home::Local
                    } else {
                        Home::Captured
                    }
                } else if f.unit.is_module(symbol) {
                    Home::Module
                } else {
                    Home::Captured
                }
            }
        };
        let link = self.link(&f.unit, span);
        let resource = match home {
            Home::Module => format!("{}::{}", f.unit.path, id.name),
            _ => id.name.to_string(),
        };
        if let Some(step) = self.emit(cx, kind, "proven", "write in source", link) {
            step.scope = Some(home);
            step.data.insert("target".into(), json!(id.name.as_str()));
            step.data.insert("resource".into(), json!(resource));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn mutation(
        &mut self,
        f: &Rc<Frame<'a>>,
        cx: &Cx,
        kind: &str,
        span: Span,
        target: Span,
        object: &Arg<'a>,
        name: Option<String>,
    ) {
        let link = self.link(&f.unit, span);
        let resource = match name {
            Some(name) if !object.id.is_empty() => format!("{}.{name}", object.id),
            _ => object.id.clone(),
        };
        let evidence = if kind.starts_with("mutation.") && object.home != Home::Unknown {
            "proven"
        } else {
            "inferred"
        };
        let text = compact(f.unit.slice(target), 80);
        if let Some(step) = self.emit(cx, kind, evidence, "write in source", link) {
            step.scope = Some(object.home);
            step.data.insert("target".into(), json!(text));
            if !resource.is_empty() {
                step.data.insert("resource".into(), json!(resource));
            }
            if !object.exact {
                step.data.insert("alias".into(), json!(true));
            }
        }
    }

    /// Name and offset of the variable or property that holds a function.
    pub(super) fn binding_name(&self, unit: &Unit<'a>, span: Span) -> Option<(String, u32)> {
        let node = unit.shape(span)?;
        match unwrap_parent(unit, node).1 {
            AstKind::VariableDeclarator(v) => v
                .id
                .get_binding_identifier()
                .map(|id| (id.name.to_string(), id.span.start)),
            AstKind::PropertyDefinition(p) => Some((unit.key(&p.key), p.key.span().start)),
            _ => None,
        }
    }
}

pub(super) fn member_name(m: &MemberExpression) -> Option<String> {
    match m {
        MemberExpression::StaticMemberExpression(s) => Some(s.property.name.to_string()),
        MemberExpression::PrivateFieldExpression(p) => Some(format!("#{}", p.field.name)),
        MemberExpression::ComputedMemberExpression(c) => match &c.expression {
            Expression::StringLiteral(s) => Some(s.value.to_string()),
            _ => None,
        },
    }
}

fn condition(unit: &Unit, e: &Expression) -> String {
    compact(unit.slice(e.without_parentheses().span()), 90)
}

/// Both sides of one evaluation of a condition.
fn decision(f: &Frame, test: Span, text: &str) -> [Guard; 2] {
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
        for (a, b) in [(" !== ", " === "), (" === ", " !== "), (" != ", " == "), (" == ", " != ")] {
            if guard.matches(a).count() == 1 {
                return guard.replacen(a, b, 1);
            }
        }
        if let Some(rest) = guard.strip_prefix('!').filter(|r| !r.starts_with(['(', '!'])) {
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

fn binary<'a>(op: BinaryOperator, a: &Arg<'a>, b: &Arg<'a>) -> Val<'a> {
    use BinaryOperator::*;
    let same = match (&a.val, &b.val) {
        (Val::Num(x), Val::Num(y)) => {
            return match op {
                Addition => Val::Num(x + y),
                Subtraction => Val::Num(x - y),
                Multiplication => Val::Num(x * y),
                Division => Val::Num(x / y),
                LessThan => Val::Bool(x < y),
                GreaterThan => Val::Bool(x > y),
                LessEqualThan => Val::Bool(x <= y),
                GreaterEqualThan => Val::Bool(x >= y),
                Equality | StrictEquality => Val::Bool(x == y),
                Inequality | StrictInequality => Val::Bool(x != y),
                _ => Val::Unknown,
            }
        }
        (Val::Str(x), Val::Str(y)) => {
            if op == Addition {
                return Val::Str(format!("{x}{y}"));
            }
            Some(x == y)
        }
        (Val::Bool(x), Val::Bool(y)) => Some(x == y),
        (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => Some(true),
        (Val::Undefined, Val::Null) | (Val::Null, Val::Undefined) => {
            return match op {
                Equality => Val::Bool(true),
                Inequality => Val::Bool(false),
                StrictEquality => Val::Bool(false),
                StrictInequality => Val::Bool(true),
                _ => Val::Unknown,
            }
        }
        (Val::Undefined | Val::Null, known) | (known, Val::Undefined | Val::Null)
            if matches!(
                known,
                Val::Bool(_) | Val::Num(_) | Val::Str(_) | Val::Func(_) | Val::Class(_)
            ) =>
        {
            Some(false)
        }
        _ => None,
    };
    match (op, same) {
        (Equality | StrictEquality, Some(x)) => Val::Bool(x),
        (Inequality | StrictInequality, Some(x)) => Val::Bool(!x),
        _ => Val::Unknown,
    }
}
