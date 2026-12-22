//! Statements in evaluation order.
use super::*;

/// How the value of an expression is used.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Use {
    Value,
    Awaited,
    /// One of several promises that are awaited together.
    Joined,
    /// One of several promises whose rejections become results.
    Settled,
    /// Passed on to the caller, who can await it.
    Returned,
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
                    let value = self.used(f, &s.expression, cx, Use::Returned)?;
                    f.returns.borrow_mut().push((value, BTreeSet::new()));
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
                f.set(symbol, value);
            }
        }
        for s in statements {
            if self.path.dead {
                break;
            }
            self.statement(f, s, cx)?;
        }
        Ok(())
    }

    pub(super) fn statement(
        &mut self,
        f: &Rc<Frame<'a>>,
        s: &'a Statement<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if self.nest >= MAX_NEST {
            self.limited = true;
            return Ok(());
        }
        self.nest += 1;
        let result = self.step(f, s, cx);
        self.nest -= 1;
        result
    }

    fn step(&mut self, f: &Rc<Frame<'a>>, s: &'a Statement<'a>, cx: &Cx) -> Result<()> {
        match s {
            Statement::BlockStatement(b) => self.block(f, &b.body, cx)?,
            Statement::ExpressionStatement(s) => {
                self.used(f, &s.expression, cx, Use::Discarded)?;
            }
            Statement::VariableDeclaration(d) => self.declare(f, d, cx)?,
            Statement::IfStatement(s) => self.choose(f, s, cx)?,
            Statement::ReturnStatement(s) => {
                let value = match &s.argument {
                    Some(e) => self.used(f, e, cx, Use::Returned)?,
                    None => Arg::new(Val::Undefined),
                };
                if !self.path.dead {
                    let control = self.path.control();
                    f.returns.borrow_mut().push((value, control));
                    self.path.leave(Exit::Return);
                }
            }
            Statement::ThrowStatement(s) => {
                self.expr(f, &s.argument, cx)?;
                let link = self.link(&f.unit, s.span);
                self.emit(cx, "error", "proven", "explicit throw", link);
                self.path.leave(Exit::Throw);
            }
            Statement::TryStatement(s) => self.attempt(f, s, cx)?,
            Statement::ForStatement(_)
            | Statement::ForInStatement(_)
            | Statement::ForOfStatement(_)
            | Statement::WhileStatement(_)
            | Statement::DoWhileStatement(_) => self.r#loop(f, s, cx)?,
            Statement::SwitchStatement(s) => self.switch(f, s, cx)?,
            Statement::BreakStatement(b) => self.jump(b.label.as_ref(), false),
            Statement::ContinueStatement(c) => self.jump(c.label.as_ref(), true),
            Statement::LabeledStatement(s) => self.labeled(f, s, cx)?,
            Statement::ClassDeclaration(c) => {
                if let Some(id) = c.id.as_ref().and_then(|id| id.symbol_id.get()) {
                    let value = self.local_class(f, c);
                    f.set(id, value);
                }
                self.class_effects(f, c, cx)?
            }
            Statement::ExportNamedDeclaration(d) => {
                if let Some(Declaration::VariableDeclaration(d)) = &d.declaration {
                    self.declare(f, d, cx)?
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn snapshot(&mut self, f: &Rc<Frame<'a>>) -> HashMap<SymbolId, Arg<'a>> {
        let binds = f.binds.borrow();
        self.work += binds.len() / 16;
        binds.clone()
    }
    pub(super) fn swap(
        &self,
        f: &Rc<Frame<'a>>,
        binds: HashMap<SymbolId, Arg<'a>>,
    ) -> HashMap<SymbolId, Arg<'a>> {
        f.version.set(f.version.get() + 1);
        f.binds.replace(binds)
    }
    /// Combine the bindings of two alternatives unless one of them left.
    pub(super) fn join(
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
            let row = json!({"site":link.json(),"condition":compact(f.unit.slice(test.span()),80),"value":value,"owner":link.owner});
            if !self.pruned.contains(&row) {
                self.pruned.push(row);
            }
        }
    }

    pub(super) fn declare(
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
        let mut value = value;
        if let (Some(value), Some(t)) = (&mut value, &pattern.type_annotation) {
            value.present |= types::definite(&t.type_annotation);
        }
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
                f.set(symbol, arg);
            }
            BindingPatternKind::AssignmentPattern(p) => {
                let value = value.unwrap_or_else(|| Arg::new(Val::Undefined));
                let name = compact(f.unit.slice(p.left.span()), 60);
                let result = self.or_default(f, value, &p.right, &name, cx)?;
                self.bind(f, &p.left, Some(result), cx)?;
            }
            BindingPatternKind::ObjectPattern(p) => {
                let value = value.unwrap_or_else(Arg::unknown);
                if self.absent(f, &value, p.span, cx) {
                    return Ok(());
                }
                let mut taken = vec![];
                for item in &p.properties {
                    if item.computed {
                        self.expr(f, item.key.to_expression(), cx)?;
                    }
                    let key = f.unit.key(&item.key);
                    taken.push((!item.computed).then(|| key.clone()));
                    let part = self.get(f, &value, &key, item.span, cx)?;
                    self.bind(f, &item.value, Some(part), cx)?;
                }
                if let Some(rest) = &p.rest {
                    let other = self.rest(f, &value, &taken, rest.span, cx)?;
                    self.bind(f, &rest.argument, Some(other), cx)?;
                }
            }
            BindingPatternKind::ArrayPattern(p) => {
                let value = value.unwrap_or_else(Arg::unknown);
                if self.absent(f, &value, p.span, cx) {
                    return Ok(());
                }
                for (i, item) in p.elements.iter().enumerate() {
                    let Some(item) = item else { continue };
                    let part = self.element_at(&value, i);
                    self.bind(f, item, Some(part), cx)?;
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
        fixed: &[Arg<'a>],
        cx: &Cx,
    ) -> Result<()> {
        let params = def.call.params();
        // After a spread of unknown length no position is known.
        let rest = args.and_then(|a| a.iter().position(|a| matches!(a.val, Val::Rest)));
        for (i, p) in params.items.iter().enumerate() {
            let value = match args {
                Some(args) if rest.is_some_and(|r| r <= i) => {
                    let mut value = args[rest.unwrap()].clone();
                    value.val = Val::Unknown;
                    value.exact = false;
                    value
                }
                Some(args) => args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| Arg::new(Val::Undefined)),
                None if i < fixed.len() => fixed[i].clone(),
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
                    Arg::object(kind, name, Home::Argument)
                }
            };
            self.bind(f, &p.pattern, Some(value), cx)?;
            // Such a parameter of a constructor is a field as well.
            if let (true, Some(id), Some(this)) = (
                p.accessibility.is_some() || p.readonly,
                p.pattern.get_binding_identifier(),
                f.this.clone(),
            ) {
                let held = id.symbol_id.get().and_then(|id| f.find(id));
                if let Some((_, held)) = held {
                    self.write_field(&this, Some(&id.name), &held, cx);
                }
            }
        }
        if let Some(rest) = &params.rest {
            let id = if args.is_some() { "" } else { "arguments" };
            let items = self.items();
            for a in args.into_iter().flatten().skip(params.items.len()) {
                self.hold(&items, a);
            }
            let mut value = Arg::object(
                Kind::Array(items),
                id.into(),
                if args.is_some() {
                    Home::Local
                } else {
                    Home::Argument
                },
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
