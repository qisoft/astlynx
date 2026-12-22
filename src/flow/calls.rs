//! Calls: which code runs, with which arguments, and what a caller sees of it.
use super::{
    builtin::Method,
    enter::{identities, promise_of},
    names::member_name,
    resolve::*,
    walk::Use,
    *,
};

pub(super) struct Site<'a> {
    callee: &'a Expression<'a>,
    arguments: &'a [Argument<'a>],
    span: Span,
    pub new: bool,
    optional: bool,
}
impl<'a> Site<'a> {
    pub fn call(c: &'a CallExpression<'a>) -> Self {
        Self {
            callee: &c.callee,
            arguments: &c.arguments,
            span: c.span,
            new: false,
            optional: c.optional,
        }
    }
    pub fn new(c: &'a NewExpression<'a>) -> Self {
        Self {
            callee: &c.callee,
            arguments: &c.arguments,
            span: c.span,
            new: true,
            optional: false,
        }
    }
}

/// A call after evaluation of its receiver and arguments.
pub(super) struct Call<'a> {
    pub unit: Rc<Unit<'a>>,
    pub recv: Option<Arg<'a>>,
    pub name: String,
    /// Callee as written.
    pub text: String,
    pub raw: String,
    pub args: Vec<Arg<'a>>,
    pub link: Link,
    pub new: bool,
    pub usage: Use,
}
impl<'a> Call<'a> {
    /// Argument at a position. After a spread nothing is known.
    pub(super) fn arg(&self, i: usize) -> Option<&Arg<'a>> {
        let rest = self.args.iter().position(|a| matches!(a.val, Val::Rest));
        self.args.get(rest.map_or(i, |r| r.min(i)))
    }
    pub(super) fn fresh(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<_> = self.args.iter().flat_map(Arg::sources).collect();
        if let Some(r) = &self.recv {
            // The object of a global function, such as Math, does not vary.
            if r.home != Home::Global {
                out.extend(r.sources());
            }
        }
        out
    }
    /// Nothing but the inputs decides the result.
    pub(super) fn plain(&self) -> Arg<'a> {
        Arg {
            fresh: self.fresh(),
            exact: false,
            ..Arg::new(Val::Object(Kind::Builtin))
        }
    }
    pub(super) fn opaque(&self) -> Arg<'a> {
        let mut out = Arg::unknown();
        out.fresh = self.fresh();
        out.fresh.insert(format!("result of {}", self.text));
        out.home = Home::Unknown;
        out
    }
}

/// How a call that settles a list of promises uses each of them.
fn joins(unit: &Unit, site: &Site) -> Option<Use> {
    let member = site.callee.get_inner_expression().as_member_expression()?;
    let platform = matches!(member.object(), Expression::Identifier(id)
        if id.name == "Promise" && unit.symbol(id).is_none());
    match member.static_property_name()? {
        "all" if platform => Some(Use::Joined),
        "allSettled" if platform => Some(Use::Settled),
        _ => None,
    }
}

fn root(e: &Expression) -> bool {
    match e.get_inner_expression() {
        Expression::Identifier(_) => true,
        e => e.as_member_expression().is_some_and(|m| root(m.object())),
    }
}

/// The receiver of an optional link inside a call chain.
pub(super) fn optional<'a>(e: &'a Expression<'a>) -> Option<&'a Expression<'a>> {
    match e.get_inner_expression() {
        Expression::CallExpression(c) => {
            if c.optional {
                Some(&c.callee)
            } else {
                optional(&c.callee)
            }
        }
        inner => {
            let m = inner.as_member_expression()?;
            if m.optional() {
                Some(m.object())
            } else {
                optional(m.object())
            }
        }
    }
}

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn call(
        &mut self,
        f: &Rc<Frame<'a>>,
        site: Site<'a>,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        let unit = &f.unit;
        let gate = if site.optional {
            Some(site.callee)
        } else {
            optional(site.callee)
        };
        let Some(gate) = gate else {
            return self.callee(f, site, cx, usage);
        };
        // It runs once and before the check.
        let target = if site.optional {
            self.target(f, gate, cx)?
        } else {
            Target {
                value: self.expr(f, gate, cx)?,
                recv: None,
                name: String::new(),
            }
        };
        let known = target.value.nullish();
        if self.path.dead || known == Some(true) {
            return Ok(Arg::new(Val::Undefined));
        }
        let fresh = target.value.sources();
        self.gates.push((f.clone(), gate.span(), target));
        let result = if known == Some(false) {
            self.callee(f, site, cx, usage)
        } else {
            let text = compact(unit.slice(gate.span()), 60);
            let inner = cx.guarded(format!("{text} != null"));
            let value = self.aside(&fresh, |e| e.callee(f, site, &inner, usage));
            value.map(|mut value| {
                value.fresh.extend(fresh);
                value.join(Arg::new(Val::Undefined))
            })
        };
        self.gates.pop();
        result
    }

    /// The result of a receiver that already ran.
    pub(super) fn gated(&self, f: &Rc<Frame<'a>>, at: Span) -> Option<Target<'a>> {
        let mut gates = self.gates.iter().rev();
        let known = gates.find(|(frame, span, _)| Rc::ptr_eq(frame, f) && *span == at);
        known.map(|(_, _, target)| target.clone())
    }

    /// Evaluate what is called, without the call.
    fn target(
        &mut self,
        f: &Rc<Frame<'a>>,
        callee: &'a Expression<'a>,
        cx: &Cx,
    ) -> Result<Target<'a>> {
        if let Some(known) = self.gated(f, callee.span()) {
            return Ok(known);
        }
        let inner = callee.get_inner_expression();
        let mut name = String::new();
        let (recv, value) = if let Expression::Super(_) = inner {
            (f.this.clone(), Arg::unknown())
        } else if let Some((m, Expression::Super(_))) =
            inner.as_member_expression().map(|m| (m, m.object()))
        {
            name = member_name(m).unwrap_or_default();
            // Its type is known here, so no override can take the call.
            let this = f.this.clone().map(|mut this| {
                if let Val::Object(Kind::Instance(_, open)) = &mut this.val {
                    *open = false;
                }
                this
            });
            (this, self.super_member(f, &name, m.span(), cx)?)
        } else if let Some(m) = inner.as_member_expression() {
            let object = self.expr(f, m.object(), cx)?;
            let mut key = member_name(m);
            if let MemberExpression::ComputedMemberExpression(c) = m {
                if let Val::Str(s) = self.expr(f, &c.expression, cx)?.val {
                    key = Some(s.to_string());
                }
            }
            let value = match (&key, &object.val) {
                (Some(key), _) => {
                    name.clone_from(key);
                    self.get(f, &object, key, m.span(), cx)?
                }
                (None, Val::Object(Kind::Literal(shape))) => self.choices(&object, shape),
                _ => object.part("[]"),
            };
            (Some(object), value)
        } else {
            (None, self.expr(f, inner, cx)?)
        };
        Ok(Target { value, recv, name })
    }

    fn callee(
        &mut self,
        f: &Rc<Frame<'a>>,
        site: Site<'a>,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        let unit = &f.unit;
        let inner = site.callee.get_inner_expression();
        let Target {
            value,
            recv,
            mut name,
        } = self.target(f, site.callee, cx)?;
        let mut args = vec![];
        let settled = joins(unit, &site);
        let before = self.rejected;
        for a in site.arguments {
            match a {
                Argument::SpreadElement(s) => {
                    self.spread_argument(f, &s.argument, cx, &mut args)?
                }
                _ => {
                    let e = a.to_expression();
                    let value = match e.get_inner_expression() {
                        // Promise.all waits for the calls in its list.
                        Expression::ArrayExpression(list) if settled.is_some() => {
                            let each = match (usage, settled) {
                                (Use::Awaited, Some(each)) => each,
                                (Use::Returned, Some(Use::Settled)) => Use::Settled,
                                _ => usage,
                            };
                            self.array(f, list, cx, each, true)?
                        }
                        _ => self.expr(f, e, cx)?,
                    };
                    args.push(value);
                }
            }
        }
        if let Some(rest) = args.iter().position(|a| matches!(a.val, Val::Rest)) {
            // Their positions are unknown, so the callee cannot bind them.
            for a in &args[rest + 1..] {
                self.release(a, "callback", cx, 0)?;
            }
        }
        // A throwing argument means that the call never happens.
        if self.path.dead {
            return Ok(Arg::unknown());
        }
        let start = site.callee.span().start;
        let (line, column) = unit.pos(start);
        let link = Link {
            path: unit.path.clone(),
            line,
            column,
            via: compact(unit.slice(Span::new(start, site.span.end)), 100),
            owner: self.owner.last().cloned().unwrap_or_default(),
            bindings: None,
            target: None,
        };
        if name.is_empty() {
            if let Expression::Identifier(id) = inner {
                name = id.name.to_string();
            }
        }
        let call = Call {
            unit: unit.clone(),
            recv,
            name,
            text: compact(unit.slice(site.callee.span()), 80),
            raw: unit.slice(site.callee.span()).chars().take(300).collect(),
            args,
            link,
            new: site.new,
            usage,
        };
        if matches!(inner, Expression::Super(_)) {
            return self.construct_parent(f, call, site.span, cx);
        }
        let rejects = std::mem::replace(&mut self.rejected, before) > before;
        let result = self.dispatch(&call, value, cx, root(inner))?;
        if rejects && settled == Some(Use::Joined) {
            self.path.leave(Exit::Throw);
        }
        Ok(result)
    }

    fn dispatch(
        &mut self,
        call: &Call<'a>,
        value: Arg<'a>,
        cx: &Cx,
        named: bool,
    ) -> Result<Arg<'a>> {
        let at = (call.link.path.clone(), call.link.line, call.link.column);
        if let Some(to) = self.overrides.get(&at).cloned() {
            let def = match self.item(&to.0, to.1, to.2)? {
                Some(Item::Callable(def)) => Some(def),
                Some(Item::Made(_, _, c)) => Some(c.def.clone()),
                _ => None,
            };
            if let Some(def) = def.filter(|d| d.call.body().is_some()) {
                self.overridden = true;
                return self.enter_call(
                    &def,
                    None,
                    call.recv.clone(),
                    &call.args,
                    call.link.clone(),
                    cx,
                    call.usage,
                );
            }
        }
        let models = &self.units.graph.config["models"][&call.text];
        if let Some(custom) = models.as_array() {
            for kind in custom.iter().filter_map(Value::as_str).take(32) {
                self.effect(call, cx, kind, "declared", "configured library model");
            }
            self.escape(call, cx)?;
            return Ok(call.opaque());
        }
        match &value.val {
            Val::Func(c) => {
                if let Some(out) = self.modeled(call, c, cx, named)? {
                    return Ok(out);
                }
                return self.function(call, c, cx);
            }
            Val::Any(choice) => {
                let mut out = self.alternatives(call, &choice.clone(), cx, false)?;
                out.fresh.extend(value.sources());
                return Ok(out);
            }
            Val::Class(class) if call.new => return self.construct(call, class.clone(), cx),
            Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_) | Val::Str(_) => {
                let link = call.link.clone();
                self.emit(cx, "error", "inferred", "callee is not a function", link);
                self.path.leave(Exit::Throw);
                return Ok(Arg::unknown());
            }
            _ => {}
        }
        if let Val::Object(Kind::External(module, path)) = &value.val {
            let (module, path) = (module.clone(), path.clone());
            return self.external(call, &module, &path, cx);
        }
        // Function.prototype helpers on a known function.
        if let Some(Val::Func(c)) = call.recv.as_ref().map(|r| &r.val) {
            match call.name.as_str() {
                "bind" => {
                    let mut next = Closure::new(c.def.clone(), c.scope.clone(), c.this.clone());
                    if !c.fixed && !c.def.call.arrow() {
                        next.this = call.arg(0).cloned();
                    }
                    next.fixed = true;
                    next.bound = c.given(call.args.get(1..).unwrap_or_default());
                    return Ok(Arg::new(Val::Func(Rc::new(next))));
                }
                "call" | "apply" => {
                    let args = if call.name == "call" {
                        call.args.get(1..).unwrap_or_default().to_vec()
                    } else {
                        vec![Arg::new(Val::Rest)]
                    };
                    let args = c.given(&args);
                    let this = match c.fixed || c.def.call.arrow() {
                        true => c.this.clone(),
                        false => call.arg(0).cloned(),
                    };
                    let link = call.link.clone();
                    return self.enter_call(
                        &c.def.clone(),
                        c.scope.clone(),
                        this,
                        &args,
                        link,
                        cx,
                        call.usage,
                    );
                }
                _ => {}
            }
        }
        if let Some(recv) = &call.recv {
            match recv.val.clone() {
                Val::Object(Kind::Interface(unit, ty)) => {
                    return self.declared(call, &unit, &ty, cx, named)
                }
                Val::Object(Kind::Instance(class, _)) => {
                    return self.declared(call, &class.unit.clone(), &class.name.clone(), cx, named)
                }
                Val::Object(Kind::Array) => {
                    return self.builtin(call, builtin::array(&call.name), "mutation.array", cx)
                }
                Val::Object(Kind::Map | Kind::Set) => {
                    return self.builtin(
                        call,
                        builtin::collection(&call.name),
                        "mutation.collection",
                        cx,
                    )
                }
                Val::Object(Kind::Promise(_)) => return self.promise(call, cx),
                Val::Object(Kind::Builtin | Kind::Request(_))
                | Val::Str(_)
                | Val::Num(_)
                | Val::Bool(_) => {
                    return self.builtin(call, Method::from(&call.name), "mutation.array", cx)
                }
                _ => {}
            }
        }
        if call.recv.is_none() && matches!(value.val, Val::Object(Kind::Builtin)) {
            // Settles a promise that this code created.
            return Ok(call.plain());
        }
        if value.home == Home::Global {
            if let Some(out) = self.global(call, &value.id, cx)? {
                return Ok(out);
            }
        }
        if named {
            if let Some(kind) = self.spelled(call) {
                return self.effectful(call, &kind, "call spelling model", cx);
            }
        }
        if let Some(recv) = &call.recv {
            if matches!(call.name.as_str(), "then" | "catch" | "finally") {
                return self.promise(call, cx);
            }
            let method = builtin::anywhere(&call.name);
            if method != Method::Unknown && recv.home != Home::Global {
                self.assumed += 1;
                return self.builtin(call, method, "mutation.array", cx);
            }
            if builtin::collection(&call.name) == Method::Collection
                && call.args.len() <= 2
                && recv.home != Home::Global
            {
                // Looks like a collection. Its type was not found.
                return self.builtin(call, Method::Collection, "mutation.collection", cx);
            }
        }
        let reason = if value.home == Home::Argument && call.recv.is_none() {
            "parameter callback"
        } else {
            "qualified, dynamic or external call"
        };
        self.unresolved(call, reason, cx)
    }

    /// The spelling is a hint. It never beats a resolved import or object.
    fn spelled(&self, call: &Call<'a>) -> Option<String> {
        let own = self
            .effects(&call.unit)
            .and_then(|e| e.models.get(&call.text))
            .map(String::as_str);
        let tail = || {
            let mut parts = call.text.rsplitn(3, '.');
            let method = parts.next()?;
            let object = parts.next()?;
            crate::graph::model(&format!("{object}.{method}"))
        };
        own.or_else(|| crate::graph::model(&call.text))
            .or_else(tail)
            .map(str::to_owned)
    }

    pub(super) fn unresolved(&mut self, call: &Call<'a>, reason: &str, cx: &Cx) -> Result<Arg<'a>> {
        let before = self.steps.len();
        self.effect(call, cx, "dispatch", "unknown", reason);
        if self.steps.len() > before {
            self.steps[before].callee = Some((call.raw.clone(), call.name.clone()));
        }
        self.escape(call, cx)?;
        for a in &call.args {
            if let Val::Object(Kind::Literal(shape)) = &a.val {
                self.epoch += 1;
                shape.blur();
            }
        }
        Ok(call.opaque())
    }

    /// Unknown code received the arguments. It may call or change them.
    pub(super) fn escape(&mut self, call: &Call<'a>, cx: &Cx) -> Result<()> {
        for a in &call.args {
            self.release(a, "callback", cx, 0)?;
        }
        Ok(())
    }

    pub(super) fn effect(
        &mut self,
        call: &Call<'a>,
        cx: &Cx,
        kind: &str,
        evidence: &'static str,
        reason: &str,
    ) {
        let details = matches!(kind, "network" | "db.write" | "event" | "fs.write")
            .then(|| self.request(call, kind));
        if let Some(step) = self.emit(cx, kind, evidence, reason, call.link.clone()) {
            if let Some(details) = details {
                step.data.extend(details);
            }
        }
    }

    /// Method, address, identity and changing inputs of an outgoing effect.
    fn request(&self, call: &Call<'a>, kind: &str) -> Map<String, Value> {
        let mut out = Map::new();
        let all: BTreeSet<_> = call.args.iter().flat_map(Arg::sources).collect();
        let (unsure, fresh): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| s.starts_with(MAYBE));
        for (key, list) in [("varies_with", fresh), ("may_vary_with", unsure)] {
            if !list.is_empty() {
                out.insert(key.into(), json!(list));
            }
        }
        let mut keys = vec![];
        for a in &call.args {
            identities(a, true, &mut vec![], &mut keys);
        }
        if kind == "network" {
            out.insert("method".into(), json!(verb(call)));
            let url = match call.arg(0).map(|a| &a.val) {
                Some(Val::Object(Kind::Request(request))) => request.prop("url").map(|u| u.val),
                known => known.cloned(),
            };
            if let Some(Val::Str(url)) = url {
                out.insert("url".into(), json!(compact(&url, 80)));
            }
        }
        if let Some((key, value, always)) = keys.into_iter().next() {
            let (unsure, fresh): (Vec<_>, Vec<_>) = value
                .sources()
                .into_iter()
                .partition(|s| s.starts_with(MAYBE));
            // Stable only if arguments and constants are all there is.
            let known = value.constant()
                || value.home == Home::Argument
                || matches!(value.val, Val::Object(Kind::Builtin));
            let repeat = if !fresh.is_empty() {
                "a repeated call can send another key"
            } else if always && value.exact_text() && known && unsure.is_empty() {
                "a repeated call sends the same key for equal arguments"
            } else {
                "unknown whether a repeated call sends the same key"
            };
            out.insert(
                "identity".into(),
                json!({"key":key,"varies_with":fresh,"may_vary_with":unsure,"repeat":repeat}),
            );
        }
        out
    }

    pub(super) fn effectful(
        &mut self,
        call: &Call<'a>,
        kind: &str,
        reason: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        self.effect(call, cx, kind, "inferred", reason);
        if kind == "transaction" {
            let inner = Cx {
                transaction: Some(call.link.at()),
                ..cx.clone()
            };
            for a in &call.args {
                if let Val::Func(c) = &a.val {
                    let out = self.callback(call, c, &[Arg::unknown()], &inner, None)?;
                    return Ok(promise_of(out));
                }
            }
        }
        self.escape(call, cx)?;
        let mut out = call.opaque();
        if matches!(kind, "random" | "time") {
            out.fresh = call.fresh();
            out.fresh.insert(kind.into());
            out.val = Val::Object(Kind::Builtin);
        }
        Ok(out)
    }

    /// Run a callback of a known function in place.
    pub(super) fn callback(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        args: &[Arg<'a>],
        cx: &Cx,
        timing: Option<&'static str>,
    ) -> Result<Arg<'a>> {
        let mut cx = cx.clone();
        cx.timing = cx.timing.or(timing);
        let mut args = c.given(args);
        while args.len() < c.def.call.params().items.len() {
            args.push(Arg::unknown());
        }
        let mut link = call.link.clone();
        link.via = call.text.clone();
        self.enter_call(
            &c.def.clone(),
            c.scope.clone(),
            c.receiver(None),
            &args,
            link,
            &cx,
            Use::Value,
        )
    }

    /// A project function whose spelling also has a model, such as db.insert.
    /// Its own code decides whether the modeled effect is there at all.
    fn modeled(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        cx: &Cx,
        named: bool,
    ) -> Result<Option<Arg<'a>>> {
        if !named || call.recv.is_none() {
            return Ok(None);
        }
        let Some(kind) = self.spelled(call) else {
            return Ok(None);
        };
        let def = c.def.clone();
        let (line, _) = def.unit.pos(def.at);
        let site = format!("{}:{line}", def.unit.path);
        if kind == "transaction" {
            let mut inner = cx.clone();
            inner.transaction = Some(call.link.at());
            if let Some(step) = self.emit(
                cx,
                &kind,
                "inferred",
                "call spelling model",
                call.link.clone(),
            ) {
                step.data.insert("implementation".into(), json!(site));
            }
            return self.function(call, c, &inner).map(Some);
        }
        let (args, this) = (c.given(&call.args), c.this.clone());
        let link = call.link.clone();
        // Its own evidence stays. The spelling only adds what the code does not
        // show, such as a store that ends in an unresolved driver.
        let hidden = self.quietly(|e| {
            e.enter_call(
                &def,
                c.scope.clone(),
                this,
                &args,
                link,
                &Cx::default(),
                call.usage,
            )?;
            let mut acts = e
                .steps
                .iter()
                .filter(|s| !s.quiet() && !s.local() && s.kind != "error")
                .peekable();
            Ok(acts.peek().is_some() && !acts.any(|s| summary::outside(&s.kind)))
        })?;
        if hidden && !self.path.dead {
            let first = self.steps.len();
            self.effect(call, cx, &kind, "inferred", "call spelling model");
            if let Some(step) = self.steps.get_mut(first) {
                step.data.insert("implementation".into(), json!(site));
            }
        }
        self.function(call, c, cx).map(Some)
    }

    fn function(&mut self, call: &Call<'a>, c: &Rc<Closure<'a>>, cx: &Cx) -> Result<Arg<'a>> {
        let recv = call.recv.as_ref();
        if let (Some(class), Some(Val::Object(Kind::Instance(_, true)))) =
            (&c.def.class, recv.map(|r| &r.val))
        {
            let own = recv.is_some_and(|r| r.id == "this");
            let (mut others, more) =
                self.implementers(&class.unit.clone(), &class.name.clone(), &c.def.name)?;
            others.retain(|d| (&d.unit.path, d.at) != (&c.def.unit.path, c.def.at));
            if !others.is_empty() {
                self.report(call, std::iter::once(&c.def).chain(&others), more);
                if !own {
                    let mut all = vec![c.clone()];
                    all.extend(
                        others
                            .into_iter()
                            .map(|def| Rc::new(Closure::new(def, None, c.this.clone()))),
                    );
                    let choice = Choice {
                        functions: all,
                        ..Choice::default()
                    };
                    return self.alternatives(call, &choice, cx, more);
                }
            }
        }
        if c.def.call.body().is_none() {
            return self.unresolved(call, "declaration without a body", cx);
        }
        self.enter_call(
            &c.def.clone(),
            c.scope.clone(),
            c.receiver(call.recv.as_ref()),
            &c.given(&call.args),
            call.link.clone(),
            cx,
            call.usage,
        )
    }

    fn report<'d>(
        &mut self,
        call: &Call<'a>,
        all: impl Iterator<Item = &'d Rc<Def<'a>>>,
        more: bool,
    ) where
        'a: 'd,
    {
        if self.silent > 0 || self.candidates.len() >= 32 {
            return;
        }
        let rows: Vec<_> = all
            .map(|d| {
                let (line, column) = d.unit.pos(d.at);
                let owner = d.class.as_ref().map(|c| c.name.clone()).unwrap_or_default();
                json!({"path":d.unit.path,"line":line,"column":column,"name":d.name,"owner":owner})
            })
            .collect();
        let mut distinct: Vec<Value> = vec![];
        for row in rows {
            if !distinct.contains(&row) {
                distinct.push(row);
            }
        }
        let rows = distinct;
        let row =
            json!({"site":call.link.json(),"via":call.link.via,"candidates":rows,"more":more});
        if !self.candidates.contains(&row) {
            self.candidates.push(row);
        }
    }

    /// Every candidate stays visible. None of them is certain.
    pub(super) fn alternatives(
        &mut self,
        call: &Call<'a>,
        choice: &Choice<'a>,
        cx: &Cx,
        more: bool,
    ) -> Result<Arg<'a>> {
        let all = &choice.functions;
        let bodies = |c: &&Rc<Closure<'a>>| c.def.call.body().is_some();
        let omitted = all
            .iter()
            .filter(bodies)
            .count()
            .saturating_sub(ALTERNATIVES);
        let more = more || omitted > 0;
        if !all.is_empty() {
            self.report(call, all.iter().map(|c| &c.def), more);
        }
        let single = all.len() == 1 && choice.globals.is_empty() && !more;
        let mut out: Option<Arg> = None;
        let activation = self.activation();
        for (i, c) in all.iter().filter(bodies).enumerate().take(ALTERNATIVES) {
            let label = match &c.def.class {
                Some(class) if !class.name.is_empty() => format!("{}.{}", class.name, c.def.name),
                _ => c.def.name.clone(),
            };
            let label = if label.is_empty() {
                format!("the function at line {}", c.def.unit.line(c.def.at))
            } else {
                label
            };
            let guard = if single {
                format!("{} selects {label}", call.text)
            } else {
                format!("{} is {label}", call.text)
            };
            let guard = Guard {
                text: guard,
                at: Some((activation, 0)),
                branch: i,
                of: 0,
            };
            let value = self.aside(&BTreeSet::new(), |e| {
                e.enter_call(
                    &c.def,
                    c.scope.clone(),
                    c.receiver(call.recv.as_ref()),
                    &c.given(&call.args),
                    call.link.clone(),
                    &cx.under(guard),
                    call.usage,
                )
            })?;
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        for (i, path) in choice.globals.iter().enumerate() {
            let inner = cx.under(Guard {
                text: format!("{} is {path}", call.text),
                at: Some((activation, 0)),
                branch: ALTERNATIVES + i,
                of: 0,
            });
            if let Some(value) = self.global(call, path, &inner)? {
                out = Some(match out {
                    Some(old) => old.join(value),
                    None => value,
                });
            }
        }
        if choice.open || omitted > 0 {
            self.limited |= omitted > 0;
            let inner = cx.guarded(format!("{} is another function", call.text));
            let reason = match omitted {
                0 => "not every candidate is known".to_owned(),
                n => format!("{n} more known candidates were not followed"),
            };
            let value = self.unresolved(call, &reason, &inner)?;
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        Ok(out.unwrap_or_else(|| call.opaque()))
    }

    /// The receiver has a declared type without an implementation of its own.
    fn declared(
        &mut self,
        call: &Call<'a>,
        unit: &Rc<Unit<'a>>,
        ty: &str,
        cx: &Cx,
        named: bool,
    ) -> Result<Arg<'a>> {
        let (found, more) = self.implementers(unit, ty, &call.name)?;
        if found.is_empty() {
            if named {
                if let Some(kind) = self.spelled(call) {
                    return self.effectful(call, &kind, "call spelling model", cx);
                }
            }
            return self.unresolved(call, "no implementation found for the declared type", cx);
        }
        let all: Vec<_> = found
            .into_iter()
            .map(|def| Rc::new(Closure::new(def, None, call.recv.clone())))
            .collect();
        self.effect(
            call,
            cx,
            "dispatch",
            "unknown",
            "declared type, runtime implementation not proven",
        );
        self.escape(call, cx)?;
        let choice = Choice {
            functions: all,
            ..Choice::default()
        };
        self.alternatives(call, &choice, cx, more)
    }
}

/// The HTTP method of a request, as far as its arguments tell.
fn verb(call: &Call) -> String {
    let name = call.name.to_ascii_uppercase();
    if ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"].contains(&name.as_str()) {
        return name;
    }
    let unknown = || "unknown".to_owned();
    // None if the options do not name a method.
    let method = |shape: &Shape| match shape.prop("method").map(|m| m.val) {
        Some(Val::Str(m)) => Some(m.to_ascii_uppercase()),
        None | Some(Val::Undefined) if !shape.is_open() => None,
        _ => Some(unknown()),
    };
    for (i, a) in call.args.iter().enumerate().rev() {
        match &a.val {
            Val::Object(Kind::Literal(shape)) => match method(shape) {
                Some(method) => return method,
                None => continue,
            },
            Val::Object(Kind::Request(shape)) => {
                return method(shape).unwrap_or_else(|| "GET".into())
            }
            // The address alone asks for the default.
            Val::Str(_) | Val::Object(Kind::Builtin) if i == 0 => {}
            Val::Undefined if i > 0 => {}
            _ => return unknown(),
        }
    }
    "GET".into()
}
