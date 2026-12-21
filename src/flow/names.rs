//! Reads and writes of names and members.
use super::{resolve::Member, walk::Use, *};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn identifier(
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

    fn input(&mut self, f: &Rc<Frame<'a>>, symbol: SymbolId, value: &Arg<'a>, span: Span, cx: &Cx) {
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
            || matches!(
                self.class_member(class, name, false),
                Some(Member::Method(..))
            )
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

    pub(super) fn read_target(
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

    pub(super) fn assign(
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

    pub(super) fn write_target(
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
            AstKind::VariableDeclarator(v) => {
                v.id.get_binding_identifier()
                    .map(|id| (id.name.to_string(), id.span.start))
            }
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
