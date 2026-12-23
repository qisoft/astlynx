//! Expressions in evaluation order.
use super::{
    calls::Site,
    promise::flat,
    walk::{condition, Use},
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

    /// Evaluate one alternative of an expression.
    pub(super) fn maybe(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
        guard: Guard,
        fresh: &BTreeSet<String>,
        usage: Use,
    ) -> Result<Arg<'a>> {
        self.aside(fresh, |engine| engine.used(f, e, &cx.under(guard), usage))
    }

    /// Run something that may not happen. A throw in it ends nothing here. The
    /// sources decide whether it runs.
    pub(super) fn aside(
        &mut self,
        fresh: &BTreeSet<String>,
        run: impl FnOnce(&mut Self) -> Result<Arg<'a>>,
    ) -> Result<Arg<'a>> {
        let before = self.path.clone();
        let mut value = Arg::unknown();
        self.arm(&before, fresh, |engine| {
            value = run(engine)?;
            Ok(())
        })?;
        Ok(value)
    }

    pub(super) fn used(
        &mut self,
        f: &Rc<Frame<'a>>,
        e: &'a Expression<'a>,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        // The receiver of an optional call ran before its check.
        if let Some(known) = self.gated(f, e.span()) {
            return Ok(known.value);
        }
        self.work += 1;
        if self.nest >= MAX_NEST || self.work > MAX_WORK {
            self.limited = true;
            return Ok(Arg::unknown());
        }
        self.nest += 1;
        let result = self.evaluate(f, e, cx, usage);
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
            Expression::StringLiteral(v) => Arg::new(Val::text(&v.value)),
            Expression::BigIntLiteral(_) => Arg::unknown(),
            Expression::RegExpLiteral(_) => Arg::new(Val::Object(Kind::Builtin)),
            Expression::TemplateLiteral(t) => {
                if let (true, Some(q)) = (t.expressions.is_empty(), t.quasis.first()) {
                    let text = q.value.cooked.as_ref().unwrap_or(&q.value.raw);
                    return Ok(Arg::new(Val::text(text)));
                }
                let mut out = Arg::new(Val::Object(Kind::Builtin));
                let mut text = Some(String::new());
                for (i, q) in t.quasis.iter().enumerate() {
                    if let Some(text) = &mut text {
                        text.push_str(q.value.cooked.as_ref().unwrap_or(&q.value.raw));
                    }
                    let Some(e) = t.expressions.get(i) else { break };
                    let value = self.expr(f, e, cx)?;
                    let link = self.link(&f.unit, e.span());
                    let value = self.converted(&value, true, &link, cx)?;
                    text = text.and_then(|text| match &value.val {
                        Val::Str(s) => Some(text + &**s),
                        Val::Num(n) => Some(text + &number(*n)),
                        _ => None,
                    });
                    text = text.filter(|t| t.len() <= MAX_TEXT);
                    out.fresh.extend(value.sources());
                }
                if let Some(text) = text {
                    out.val = Val::text(&text);
                }
                out
            }
            Expression::TaggedTemplateExpression(t) => self.call(f, Site::tag(t), cx, usage)?,
            Expression::Identifier(id) => self.identifier(f, id, cx)?,
            Expression::ThisExpression(_) => f
                .this
                .clone()
                .unwrap_or_else(|| Arg::object(Kind::Unknown, "this".into(), Home::Receiver)),
            Expression::Super(_) => f.this.clone().unwrap_or_else(Arg::unknown),
            Expression::MetaProperty(_) => {
                Arg::object(Kind::Builtin, "import.meta".into(), Home::Global)
            }
            Expression::ArrayExpression(a) => self.array(f, a, cx, Use::Value, false)?,
            Expression::ObjectExpression(o) => {
                let shape = self.shape();
                let mut fresh = BTreeSet::new();
                for p in &o.properties {
                    match p {
                        ObjectPropertyKind::SpreadProperty(s) => {
                            let value = self.expr(f, &s.argument, cx)?;
                            fresh.extend(value.sources());
                            self.spread(f, &shape, &value, &[], s.span, cx)?;
                        }
                        ObjectPropertyKind::ObjectProperty(p) => {
                            let mut name = Some(f.unit.key(&p.key));
                            if p.computed {
                                name = match self.expr(f, p.key.to_expression(), cx)?.val {
                                    Val::Str(s) => Some(s.to_string()),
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
                                    (Some(name), kind) => shape.accessor(
                                        name.into(),
                                        kind == PropertyKind::Set,
                                        c.clone(),
                                    ),
                                    (None, _) => {
                                        self.limited = true;
                                        shape.blur()
                                    }
                                }
                                continue;
                            }
                            let value = match method {
                                Some(value) => value,
                                None => self.expr(f, &p.value, cx)?,
                            };
                            fresh.extend(value.sources());
                            let plain = !(p.computed || p.shorthand || p.method);
                            match name {
                                // It is no property. The object inherits from it.
                                Some(name) if plain && name == "__proto__" => {
                                    self.release(&value, "stored_callback", cx, 0)?;
                                    shape.blur()
                                }
                                Some(name) => self.define(&shape, name.into(), value),
                                // It may replace any property before it.
                                None => {
                                    self.release(&value, "stored_callback", cx, 0)?;
                                    shape.blur()
                                }
                            }
                        }
                    }
                }
                let mut out = self.fresh_object(f, Kind::Literal(shape), o.span, "object");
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
                self.local_class(f, c)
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
                            let fresh = old.sources();
                            let mut new = self.aside(&fresh, |e| set(e, &inner))?;
                            new.fresh.extend(fresh);
                            Ok(old.join(new))
                        }
                    };
                }
                // The assigned value is awaited or returned as well.
                let right = match usage {
                    Use::Discarded => Use::Value,
                    other => other,
                };
                let mut value = self.used(f, &a.right, cx, right)?;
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
                let old = self.read_place(f, &place, cx)?;
                let mut next = Arg::new(Val::Unknown);
                next.fresh = old.sources();
                let kind = "mutation.increment";
                self.store(f, place, next.clone(), kind, u.span, cx)?;
                next
            }
            Expression::UnaryExpression(u) => {
                if u.operator == UnaryOperator::Delete {
                    let inner = u.argument.get_inner_expression();
                    let target = match inner {
                        Expression::ChainExpression(c) => c.expression.as_member_expression(),
                        inner => inner.as_member_expression(),
                    };
                    return match target {
                        Some(m) => self.unset(f, m, u.span, cx),
                        None => self.expr(f, inner, cx).map(|_| Arg::unknown()),
                    };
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
                let mut left = self.expr(f, &b.left, cx)?;
                let mut right = self.expr(f, &b.right, cx)?;
                // Two objects are compared as they are.
                let plain = |a: &Arg| a.state().is_none() && a.either().is_none();
                let equal = b.operator.is_equality();
                let converts = match b.operator {
                    BinaryOperator::StrictEquality
                    | BinaryOperator::StrictInequality
                    | BinaryOperator::In
                    | BinaryOperator::Instanceof => false,
                    _ if equal => plain(&left) != plain(&right),
                    _ => !(plain(&left) && plain(&right)),
                };
                let absent = |a: &Arg| a.nullish() == Some(true);
                if converts && !(equal && (absent(&left) || absent(&right))) {
                    let link = self.link(&f.unit, b.span);
                    left = self.converted(&left, false, &link, cx)?;
                    right = self.converted(&right, false, &link, cx)?;
                }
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
                    Some(true) => self.used(f, &l.right, cx, usage)?,
                    None => {
                        let text = condition(&f.unit, &l.left);
                        let [yes, no] = self.decision(&text);
                        let guard = match l.operator {
                            LogicalOperator::And => yes,
                            LogicalOperator::Or => no,
                            LogicalOperator::Coalesce => Guard::text(format!("{text} == null")),
                        };
                        let fresh = left.sources();
                        let mut right = self.maybe(f, &l.right, cx, guard, &fresh, usage)?;
                        right.fresh.extend(fresh);
                        left.join(right)
                    }
                }
            }
            Expression::ConditionalExpression(c) => {
                let test = self.expr(f, &c.test, cx)?;
                match test.truth() {
                    Some(true) => {
                        self.prune(f, c.alternate.span(), &c.test, true);
                        self.used(f, &c.consequent, cx, usage)?
                    }
                    Some(false) => {
                        self.prune(f, c.consequent.span(), &c.test, false);
                        self.used(f, &c.alternate, cx, usage)?
                    }
                    None => {
                        let guard = condition(&f.unit, &c.test);
                        let [taken, other] = self.decision(&guard);
                        let fresh = test.sources();
                        let before = self.path.clone();
                        let mut both = vec![];
                        let mut ends = vec![];
                        for (e, guard) in [(&c.consequent, taken), (&c.alternate, other)] {
                            ends.push(self.arm(&before, &fresh, |engine| {
                                both.push(engine.used(f, e, &cx.under(guard), usage)?);
                                Ok(())
                            })?);
                        }
                        let (no, yes) = (ends.pop().unwrap(), ends.pop().unwrap());
                        self.merge(yes, no, None);
                        let (no, yes) = (both.pop().unwrap(), both.pop().unwrap());
                        let same = yes.identical(&no);
                        let mut value = yes.join(no);
                        if !same {
                            value.fresh.extend(fresh);
                        }
                        value
                    }
                }
            }
            Expression::SequenceExpression(s) => {
                let mut last = Arg::unknown();
                for (i, e) in s.expressions.iter().enumerate() {
                    let usage = match i + 1 == s.expressions.len() {
                        true => usage,
                        false => Use::Discarded,
                    };
                    last = self.used(f, e, cx, usage)?;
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
                let value = self.awaited(f, value, a.span, Use::Awaited, cx)?;
                if matches!(value.val, Val::Object(Kind::Promise(..))) {
                    self.waited(&value.id);
                    self.handled(&value.id, cx.caught, cx);
                }
                let link = self.link(&f.unit, a.span);
                self.emit(cx, "await", "proven", "suspends", link);
                self.give_way(self.steps.len());
                self.suspend();
                match value.fate() {
                    Fate::Rejects => self.path.leave(Exit::Throw),
                    Fate::Never => self.path.dead = true,
                    _ => {}
                }
                flat(value)
            }
            Expression::YieldExpression(y) => {
                if let Some(e) = &y.argument {
                    self.expr(f, e, cx)?;
                }
                let link = self.link(&f.unit, y.span);
                self.emit(cx, "await", "proven", "yields", link);
                self.suspend();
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
                if let Some(options) = &i.options {
                    self.expr(f, options, cx)?;
                }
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

    /// The steps of a list of promises belong to calls that overlap.
    pub(super) fn array(
        &mut self,
        f: &Rc<Frame<'a>>,
        a: &'a ArrayExpression<'a>,
        cx: &Cx,
        usage: Use,
        overlap: bool,
    ) -> Result<Arg<'a>> {
        let items = self.shape();
        let mut out = self.fresh_object(f, Kind::Array(items.clone()), a.span, "array");
        let start = self.steps.len();
        let group = self.activation();
        let several =
            |e: &ArrayExpressionElement| matches!(e, ArrayExpressionElement::SpreadElement(_));
        let overlaps = self.overlaps;
        self.overlaps |= overlap && (a.elements.len() > 1 || a.elements.iter().any(several));
        for (i, item) in a.elements.iter().enumerate() {
            let first = self.steps.len();
            let value = match item {
                ArrayExpressionElement::SpreadElement(s) => {
                    let list = self.expr(f, &s.argument, cx)?;
                    self.absent(f, &list, s.span, cx);
                    self.hold_items(&items, &list);
                    list
                }
                ArrayExpressionElement::Elision(_) => {
                    let at = items.len();
                    self.hold(&items, &Arg::new(Val::Undefined));
                    if items.len() > at {
                        items.hole(&at.to_string());
                    }
                    continue;
                }
                _ => {
                    let value = self.used(f, item.to_expression(), cx, usage)?;
                    self.hold(&items, &value);
                    value
                }
            };
            out.fresh.extend(value.sources());
            if overlap {
                for step in &mut self.steps[first..] {
                    step.groups.push((group, i));
                }
            }
        }
        self.overlaps = overlaps;
        if overlap {
            self.interleave(start);
        }
        Ok(out)
    }

    /// Every call of a list runs up to its first suspension before any of them
    /// goes on.
    fn interleave(&mut self, start: usize) {
        let own = |s: &Step| s.kind == "await" && s.chain.len() == 1;
        let from = self.steps[start..].iter().rposition(own);
        let from = start + from.map_or(0, |i| i + 1);
        let all = self.steps.split_off(from);
        let (late, first): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| s.late);
        self.steps.extend(first);
        self.steps.extend(late);
        self.risks.iter_mut().for_each(|r| *r = (*r).min(from));
        self.handed.retain(|(_, _, range)| range.end <= from);
    }

    /// The object behind `...rest`. A key without a name was computed.
    pub(super) fn rest(
        &mut self,
        f: &Rc<Frame<'a>>,
        value: &Arg<'a>,
        taken: &[Option<String>],
        span: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        if !matches!(value.val, Val::Object(Kind::Literal(_))) {
            return Ok(value.part("…"));
        }
        let shape = self.shape();
        let known: Vec<_> = taken.iter().flatten().map(String::as_str).collect();
        self.spread(f, &shape, value, &known, span, cx)?;
        if known.len() < taken.len() {
            shape.blur();
        }
        let mut out = self.fresh_object(f, Kind::Literal(shape), span, "rest");
        out.fresh = value.sources();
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
        if self.absent(f, &value, list.span(), cx) {
            return Ok(());
        }
        self.unpack(&value, cx, out)
    }

    /// The items of a list as arguments.
    pub(super) fn unpack(&mut self, list: &Arg<'a>, cx: &Cx, out: &mut Vec<Arg<'a>>) -> Result<()> {
        if list.nullish() == Some(true) {
            return Ok(());
        }
        if let Some(items) = self.every_item(list) {
            out.extend(items);
            return Ok(());
        }
        // Their positions are unknown, so no parameter can hold them.
        for (_, item) in list.items().map(|i| i.entries()).unwrap_or_default() {
            self.release(&item, "callback", cx, 0)?;
        }
        let mut rest = list.part("[]");
        (rest.val, rest.exact) = (Val::Rest, false);
        out.push(rest);
        Ok(())
    }

    /// Copy the properties of `value`, except some, over those of a new object.
    pub(super) fn spread(
        &mut self,
        f: &Rc<Frame<'a>>,
        shape: &Shape<'a>,
        value: &Arg<'a>,
        except: &[&str],
        span: Span,
        cx: &Cx,
    ) -> Result<()> {
        if matches!(
            value.val,
            Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_)
        ) {
            return Ok(());
        }
        let Some((value, source)) = self.own_fields(value) else {
            shape.blur();
            return Ok(());
        };
        let value = &value;
        if source.is_open() {
            shape.blur();
        }
        for name in source.names() {
            if self.work > MAX_WORK {
                break;
            }
            if except.contains(&&*name) {
                continue;
            }
            let mut next = self.get(f, value, &name, span, cx)?;
            let sure = value.exact && !source.is_doubted(&name);
            if !sure && shape.has_accessor(&name) {
                shape.compete(&name, next);
                continue;
            }
            if !sure {
                // The object may be absent, as in ...(x && {a: 1}).
                let old = shape.prop(&name);
                next = old.unwrap_or_else(|| Arg::new(Val::Undefined)).join(next);
            }
            self.define(shape, name, next);
        }
        Ok(())
    }

    fn jsx(&mut self, f: &Rc<Frame<'a>>, j: &'a JSXElement<'a>, cx: &Cx) -> Result<()> {
        for item in &j.opening_element.attributes {
            match item {
                JSXAttributeItem::SpreadAttribute(s) => {
                    let value = self.expr(f, &s.argument, cx)?;
                    let own = self.shape();
                    self.spread(f, &own, &value, &[], s.span, cx)?;
                    for (_, value) in own.entries() {
                        self.release(&value, "event_handler", cx, 0)?;
                    }
                }
                JSXAttributeItem::Attribute(a) => match &a.value {
                    Some(JSXAttributeValue::ExpressionContainer(c)) => {
                        if let Some(e) = c.expression.as_expression() {
                            let value = self.expr(f, e, cx)?;
                            self.release(&value, "event_handler", cx, 0)?;
                        }
                    }
                    Some(JSXAttributeValue::Element(e)) => self.jsx(f, e, cx)?,
                    Some(JSXAttributeValue::Fragment(e)) => {
                        self.jsx_children(f, &e.children, cx)?
                    }
                    Some(JSXAttributeValue::StringLiteral(_)) | None => {}
                },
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

    /// The base and static initializers run with the class itself.
    pub(super) fn class_effects(
        &mut self,
        f: &Rc<Frame<'a>>,
        c: &'a Class<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let Some(base) = &c.super_class {
            self.expr(f, base, cx)?;
        }
        for item in &c.body.body {
            if let Some(key) = item.property_key().filter(|_| item.computed()) {
                self.expr(f, key.to_expression(), cx)?;
            }
        }
        // Their code sees the names around, but `this` is the class.
        let this = self.local_class(f, c);
        let inner = self.frame(f.id, &f.unit, Some(f.clone()), Some(this), f.module);
        for item in &c.body.body {
            match item {
                ClassElement::PropertyDefinition(p) if p.r#static => {
                    if let Some(v) = &p.value {
                        self.expr(&inner, v, cx)?;
                    }
                }
                ClassElement::StaticBlock(b) => self.block(&inner, &b.body, cx)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// The class of a declaration or an expression inside of a function.
    pub(super) fn local_class(&self, f: &Rc<Frame<'a>>, c: &'a Class<'a>) -> Arg<'a> {
        let known = self.class_ref(&f.unit, c);
        let class = Rc::new(ClassRef {
            unit: f.unit.clone(),
            name: known.name.clone(),
            class: c,
            scope: Some(f.clone()),
        });
        let home = Home::Local;
        Arg {
            home,
            ..members::class_value(&class)
        }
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

/// A number as JavaScript prints it.
fn number(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n.is_nan() || (1e-6..1e21).contains(&n.abs()) {
        return n.to_string();
    }
    let text = format!("{n:e}");
    match text.contains("e-") {
        true => text,
        false => text.replace('e', "e+"),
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
                return Val::text(&format!("{x}{y}"));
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
