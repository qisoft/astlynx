//! Expressions in evaluation order.
use super::{
    calls::Site,
    names::member_name,
    walk::{condition, decision, Use},
    *,
};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn expr(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        self.used(f, e, cx, Use::Value)
    }

    pub(super) fn maybe(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
        guard: Guard,
    ) -> Result<Arg<'a>> {
        self.aside(|engine| engine.expr(f, e, &cx.under(guard)))
    }

    /// Run something that may not happen. A throw in it ends nothing here.
    pub(super) fn aside(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<Arg<'a>>,
    ) -> Result<Arg<'a>> {
        let before = self.path.clone();
        let mut value = Arg::unknown();
        let end = self.arm(&before, |engine| {
            value = run(engine)?;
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
        self.work += 1;
        if self.nest >= MAX_NEST || self.work > MAX_WORK {
            self.limited = true;
            return Ok(Arg::unknown());
        }
        // The receiver of an optional call runs before its check.
        let gate = self
            .gates
            .iter()
            .rposition(|(id, span, _)| *id == f.id && *span == e.span());
        self.nest += 1;
        let result = match gate {
            Some(i) => {
                let gates = self.gates.split_off(i);
                let result = self.evaluate(f, e, &gates[0].2.clone(), usage);
                self.gates.extend(gates);
                result
            }
            None => self.evaluate(f, e, cx, usage),
        };
        self.nest -= 1;
        result
    }

    fn evaluate(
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
                    text = text.filter(|t| t.len() <= MAX_TEXT);
                    out.fresh.extend(value.sources());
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
            Expression::ThisExpression(_) => f
                .this
                .clone()
                .unwrap_or_else(|| Arg::object(Kind::Unknown, "this".into(), Home::Receiver)),
            Expression::Super(_) => f.this.clone().unwrap_or_else(Arg::unknown),
            Expression::MetaProperty(_) => {
                Arg::object(Kind::Builtin, "import.meta".into(), Home::Global)
            }
            Expression::ArrayExpression(a) => self.array(f, a, cx, Use::Value)?,
            Expression::ObjectExpression(o) => {
                let shape = Shape::default();
                let mut fresh = BTreeSet::new();
                for p in &o.properties {
                    match p {
                        ObjectPropertyKind::SpreadProperty(s) => {
                            let value = self.expr(f, &s.argument, cx)?;
                            fresh.extend(value.sources());
                            self.spread(f, &shape, &value, s.span, cx)?;
                        }
                        ObjectPropertyKind::ObjectProperty(p) => {
                            let mut name = Some(f.unit.key(&p.key));
                            if p.computed {
                                name = match self.expr(f, p.key.to_expression(), cx)?.val {
                                    Val::Str(s) => Some(s),
                                    _ => None,
                                };
                            }
                            let method = match &p.value {
                                Expression::FunctionExpression(func)
                                    if p.method || p.kind != PropertyKind::Init =>
                                {
                                    Some(self.closure(
                                        f,
                                        Callable::Function(func),
                                        name.clone().unwrap_or_default(),
                                        p.key.span().start,
                                        p.span,
                                    ))
                                }
                                _ => None,
                            };
                            if let (true, Some(Val::Func(c))) = (
                                p.kind != PropertyKind::Init,
                                method.as_ref().map(|m| &m.val),
                            ) {
                                match (name, p.kind) {
                                    (Some(name), kind) => {
                                        shape.accessor(&name, kind == PropertyKind::Set, c.clone())
                                    }
                                    (None, _) => shape.blur(),
                                }
                                continue;
                            }
                            let value = match method {
                                Some(value) => value,
                                None => self.expr(f, &p.value, cx)?,
                            };
                            fresh.extend(value.sources());
                            match name {
                                Some(name) => shape.put(&name, value),
                                // It may replace any property before it.
                                None => {
                                    self.release(&value, "stored_callback", cx, 0)?;
                                    shape.blur()
                                }
                            }
                        }
                    }
                }
                let mut out = self.fresh_object(f, Kind::Literal(Rc::new(shape)), o.span, "object");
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
                    name: c
                        .id
                        .as_ref()
                        .map_or_else(String::new, |i| i.name.to_string()),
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
                // The target is evaluated before the value.
                let place = match a.left.as_simple_assignment_target() {
                    Some(t) => Some(self.place(f, t, cx)?),
                    None => None,
                };
                let old = match place.as_ref().filter(|_| !a.operator.is_assign()) {
                    Some(place) => self.read_place(f, place, cx)?,
                    None => Arg::unknown(),
                };
                if logical {
                    let runs = match a.operator {
                        AssignmentOperator::LogicalAnd => old.truth(),
                        AssignmentOperator::LogicalNullish => old.nullish(),
                        _ => old.truth().map(|t| !t),
                    };
                    let left = compact(f.unit.slice(a.left.span()), 60);
                    let guard = match a.operator {
                        AssignmentOperator::LogicalAnd => left,
                        AssignmentOperator::LogicalNullish => format!("{left} == null"),
                        _ => format!("!({left})"),
                    };
                    let set = |e: &mut Self, cx: &Cx| {
                        let value = e.expr(f, &a.right, cx)?;
                        if let Some(place) = place {
                            e.store(f, place, value.clone(), kind, a.left.span(), cx)?;
                        }
                        Ok(value)
                    };
                    return match runs {
                        Some(false) => Ok(old),
                        Some(true) => set(self, cx),
                        None => {
                            let inner = cx.guarded(guard);
                            let new = self.aside(|e| set(e, &inner))?;
                            Ok(old.join(new))
                        }
                    };
                }
                let mut value = self.expr(f, &a.right, cx)?;
                if let Some(op) = a.operator.to_binary_operator() {
                    let mut out = Arg::new(binary(op, &old, &value));
                    out.fresh = old.sources();
                    out.fresh.extend(value.sources());
                    value = out;
                }
                match place {
                    Some(place) => self.store(f, place, value.clone(), kind, a.left.span(), cx)?,
                    None => self.assign(f, &a.left, value.clone(), kind, cx)?,
                }
                value
            }
            Expression::UpdateExpression(u) => {
                let place = self.place(f, &u.argument, cx)?;
                self.read_place(f, &place, cx)?;
                self.store(f, place, Arg::unknown(), "mutation.increment", u.span, cx)?;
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
                        self.mutation(
                            f,
                            cx,
                            "mutation.delete",
                            u.span,
                            m.span(),
                            &object,
                            member_name(m),
                        );
                        if let Val::Object(Kind::Literal(shape)) = &object.val {
                            self.epoch += 1;
                            match member_name(m) {
                                Some(name) => {
                                    let old = shape.prop(&name);
                                    let gone = Arg::new(Val::Undefined);
                                    shape.put(&name, old.map_or(gone.clone(), |o| o.join(gone)));
                                }
                                None => shape.blur(),
                            }
                        }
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
                out.fresh = value.sources();
                out
            }
            Expression::BinaryExpression(b) => {
                let left = self.expr(f, &b.left, cx)?;
                let right = self.expr(f, &b.right, cx)?;
                let mut out = Arg::new(binary(b.operator, &left, &right));
                out.fresh = left.sources();
                out.fresh.extend(right.sources());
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
                    LogicalOperator::Coalesce => left.nullish(),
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
                ChainElement::CallExpression(call) => self.call(f, Site::call(call), cx, usage)?,
                ChainElement::TSNonNullExpression(e) => self.expr(f, &e.expression, cx)?,
                other => self.member_expr(f, other.to_member_expression(), cx)?,
            },
            Expression::CallExpression(c) => self.call(f, Site::call(c), cx, usage)?,
            Expression::NewExpression(c) => self.call(f, Site::new(c), cx, usage)?,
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

    pub(super) fn array(
        &mut self,
        f: &Rc<Frame<'a>>,
        a: &'a ArrayExpression<'a>,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        let mut out = self.fresh_object(f, Kind::Array, a.span, "array");
        for item in &a.elements {
            let value = match item {
                ArrayExpressionElement::SpreadElement(s) => self.expr(f, &s.argument, cx)?,
                ArrayExpressionElement::Elision(_) => continue,
                _ => self.used(f, item.to_expression(), cx, usage)?,
            };
            out.fresh.extend(value.sources());
        }
        Ok(out)
    }

    /// Arguments of `...list`. A literal list has known positions.
    pub(super) fn spread_argument(
        &mut self,
        f: &Rc<Frame<'a>>,
        list: &'a Expression<'a>,
        cx: &Cx,
        out: &mut Vec<Arg<'a>>,
    ) -> Result<()> {
        if let Expression::ArrayExpression(a) = list.get_inner_expression() {
            for item in &a.elements {
                match item {
                    ArrayExpressionElement::SpreadElement(s) => {
                        self.spread_argument(f, &s.argument, cx, out)?
                    }
                    ArrayExpressionElement::Elision(_) => out.push(Arg::new(Val::Undefined)),
                    _ => out.push(self.expr(f, item.to_expression(), cx)?),
                }
            }
            return Ok(());
        }
        let value = self.expr(f, list, cx)?;
        let mut rest = value.part("[]");
        (rest.val, rest.exact) = (Val::Rest, false);
        out.push(rest);
        Ok(())
    }

    /// Copy the properties of `value` over those of a new object.
    pub(super) fn spread(
        &mut self,
        f: &Rc<Frame<'a>>,
        shape: &Shape<'a>,
        value: &Arg<'a>,
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        let source = match &value.val {
            Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_) => return Ok(()),
            Val::Object(Kind::Literal(source)) => source.clone(),
            _ => {
                shape.blur();
                return Ok(());
            }
        };
        if source.is_open() {
            shape.blur();
        }
        for name in source.names() {
            let mut next = self.get(f, value, &name, span, cx)?;
            if !value.exact {
                // The object may be absent, as in ...(x && {a: 1}).
                let old = shape.prop(&name);
                next = old.unwrap_or_else(|| Arg::new(Val::Undefined)).join(next);
            }
            shape.put(&name, next);
        }
        Ok(())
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
    pub(super) fn class_effects(
        &mut self,
        f: &Rc<Frame<'a>>,
        c: &'a Class<'a>,
        cx: &Cx,
    ) -> Result<()> {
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
        Arg::object(
            kind,
            format!("{}:{line}:{column}::{label}", f.unit.path),
            home,
        )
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
        let def = Def {
            unit: f.unit.clone(),
            name,
            at,
            span,
            call,
            class: None,
        };
        let closure = Closure::new(Rc::new(def), Some(f.clone()), this);
        Arg::new(Val::Func(Rc::new(closure)))
    }
}

pub(super) fn binary<'a>(op: BinaryOperator, a: &Arg<'a>, b: &Arg<'a>) -> Val<'a> {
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
                if x.len() + y.len() > MAX_TEXT {
                    return Val::Object(Kind::Builtin);
                }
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
