//! Calls: which code runs, with which arguments, and what a caller sees of it.
use super::{resolve::*, walk::Use, *};

pub(super) struct Site<'a> {
    callee: &'a Expression<'a>,
    arguments: &'a [Argument<'a>],
    span: Span,
    new: bool,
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
struct Call<'a> {
    unit: Rc<Unit<'a>>,
    recv: Option<Arg<'a>>,
    name: String,
    /// Callee as written.
    text: String,
    raw: String,
    args: Vec<Arg<'a>>,
    link: Link,
    new: bool,
    usage: Use,
}
impl<'a> Call<'a> {
    fn arg(&self, i: usize) -> Option<&Arg<'a>> {
        self.args.get(i)
    }
    fn fresh(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<_> = self
            .args
            .iter()
            .flat_map(|a| a.fresh.iter().cloned())
            .collect();
        if let Some(r) = &self.recv {
            out.extend(r.fresh.iter().cloned());
        }
        out
    }
    /// Nothing but the inputs decides the result.
    fn plain(&self) -> Arg<'a> {
        Arg {
            fresh: self.fresh(),
            exact: false,
            ..Arg::new(Val::Object(Kind::Builtin))
        }
    }
    fn opaque(&self) -> Arg<'a> {
        let mut out = Arg::unknown();
        out.fresh = self.fresh();
        out.fresh.insert(format!("result of {}", self.text));
        out.home = Home::Unknown;
        out
    }
}

fn root(e: &Expression) -> bool {
    match e.get_inner_expression() {
        Expression::Identifier(_) => true,
        e => e.as_member_expression().is_some_and(|m| root(m.object())),
    }
}

/// The receiver of an optional link inside a call chain.
fn optional<'a>(e: &'a Expression<'a>) -> Option<&'a Expression<'a>> {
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
        let inner = site.callee.get_inner_expression();
        let mut cx = cx.clone();
        let gate = if site.optional {
            Some(site.callee)
        } else {
            optional(site.callee)
        };
        if let Some(gate) = gate {
            let value = self.quietly(|e| e.expr(f, gate, &Cx::default()))?;
            match value.missing() {
                Some(true) => {
                    self.expr(f, gate, &cx)?;
                    return Ok(Arg::new(Val::Undefined));
                }
                Some(false) => {}
                None if matches!(value.val, Val::Func(_)) && value.exact => {}
                None => cx = cx.guarded(format!("{} != null", compact(unit.slice(gate.span()), 60))),
            }
        }
        let cx = &cx;
        let mut name = String::new();
        let (recv, value) = if let Expression::Super(_) = inner {
            (f.this.clone(), Arg::unknown())
        } else if let Some(m) = inner.as_member_expression() {
            let object = self.expr(f, m.object(), cx)?;
            let mut key = walk::member_name(m);
            if let MemberExpression::ComputedMemberExpression(c) = m {
                if let Val::Str(s) = self.expr(f, &c.expression, cx)?.val {
                    key = Some(s);
                }
            }
            let value = match (&key, &object.val) {
                (Some(key), _) => {
                    name.clone_from(key);
                    self.receiver_read(f, &object, key, m.span(), cx);
                    self.member(&object, key)
                }
                (None, Val::Object(Kind::Literal(shape))) => self.choices(&object, shape),
                _ => object.part("[]"),
            };
            (Some(object), value)
        } else {
            (None, self.expr(f, inner, cx)?)
        };
        let mut args = vec![];
        for a in site.arguments {
            match a {
                Argument::SpreadElement(s) => {
                    let list = self.expr(f, &s.argument, cx)?;
                    for _ in 0..8 {
                        args.push(Arg {
                            exact: false,
                            ..list.part("[]")
                        });
                    }
                }
                _ => args.push(self.expr(f, a.to_expression(), cx)?),
            }
        }
        // A throwing argument means that the call never happens.
        if self.path.dead.is_some() {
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
            return self.construct_parent(f, call, cx);
        }
        let result = self.dispatch(&call, value, cx, root(inner))?;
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
            if let Some(Item::Callable(def)) = self.item(&to.0, to.1, to.2)? {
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
            Val::Any(choice) => return self.alternatives(call, &choice.clone(), cx, false),
            Val::Class(class) if call.new => return self.construct(call, class.clone(), cx),
            Val::Undefined | Val::Null | Val::Bool(_) | Val::Num(_) | Val::Str(_) => {
                let link = call.link.clone();
                self.emit(cx, "error", "inferred", "callee is not a function", link);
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
                "bind" => return Ok(call.recv.clone().unwrap()),
                "call" | "apply" => {
                    let args = if call.name == "call" {
                        call.args.get(1..).unwrap_or_default().to_vec()
                    } else {
                        vec![Arg::unknown(); c.def.call.params().items.len()]
                    };
                    let this = call.arg(0).cloned().or(c.this.clone());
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
                Val::Object(Kind::Builtin) | Val::Str(_) | Val::Num(_) | Val::Bool(_) => {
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

    fn unresolved(&mut self, call: &Call<'a>, reason: &str, cx: &Cx) -> Result<Arg<'a>> {
        let before = self.steps.len();
        self.effect(call, cx, "dispatch", "unknown", reason);
        if self.steps.len() > before {
            self.steps[before].callee = Some((call.raw.clone(), call.name.clone()));
        }
        self.escape(call, cx)?;
        Ok(call.opaque())
    }

    /// Unknown code received the arguments. It may call or change them.
    fn escape(&mut self, call: &Call<'a>, cx: &Cx) -> Result<()> {
        for a in &call.args {
            self.release(a, "callback", cx, 0)?;
        }
        Ok(())
    }

    fn effect(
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
        let fresh: Vec<_> = call
            .args
            .iter()
            .flat_map(|a| a.fresh.iter())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect();
        if !fresh.is_empty() {
            out.insert("varies_with".into(), json!(fresh));
        }
        let mut keys = vec![];
        for a in &call.args {
            identities(a, 0, &mut keys);
        }
        if kind == "network" {
            let verb = call.name.to_ascii_uppercase();
            let known = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];
            let options = call.args.iter().find_map(|a| match &a.val {
                Val::Object(Kind::Literal(shape)) => Some((
                    shape.props.borrow().get("method").map(|m| m.describe()),
                    shape.open.get(),
                )),
                _ => None,
            });
            let method = if known.contains(&verb.as_str()) {
                verb
            } else {
                match options {
                    Some((Some(Some(m)), _)) => m.trim_matches('"').to_ascii_uppercase(),
                    Some((None, false)) => "GET".into(),
                    None if call.args.len() < 2 => "GET".into(),
                    _ => "unknown".into(),
                }
            };
            out.insert("method".into(), json!(method));
            if let Some(Val::Str(url)) = call.arg(0).map(|a| &a.val) {
                out.insert("url".into(), json!(compact(url, 80)));
            }
        }
        if let Some((key, value)) = keys.into_iter().next() {
            out.insert(
                "identity".into(),
                json!({"key":key,"varies_with":value.fresh,"certain":value.exact}),
            );
        }
        out
    }

    fn effectful(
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
    fn callback(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        args: &[Arg<'a>],
        cx: &Cx,
        timing: Option<&'static str>,
    ) -> Result<Arg<'a>> {
        c.called.set(true);
        let mut cx = cx.clone();
        cx.timing = cx.timing.or(timing);
        let mut args = args.to_vec();
        while args.len() < c.def.call.params().items.len() {
            args.push(Arg::unknown());
        }
        let mut link = call.link.clone();
        link.via = call.text.clone();
        self.enter_call(
            &c.def.clone(),
            c.scope.clone(),
            c.this.clone(),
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
            if let Some(step) =
                self.emit(cx, &kind, "inferred", "call spelling model", call.link.clone())
            {
                step.data.insert("implementation".into(), json!(site));
            }
            return self.function(call, c, &inner).map(Some);
        }
        let (args, this) = (call.args.clone(), c.this.clone());
        let link = call.link.clone();
        let (value, acts) = self.quietly(|e| {
            let value =
                e.enter_call(&def, c.scope.clone(), this, &args, link, &Cx::default(), call.usage)?;
            let acts = e.steps.iter().any(|s| {
                !s.quiet() && !s.local() && s.kind != "error"
            });
            Ok((value, acts))
        })?;
        if acts {
            self.visited.push(def.clone());
            self.effect(call, cx, &kind, "inferred", "call spelling model");
            if let Some(step) = self.steps.last_mut().filter(|_| self.path.dead.is_none()) {
                step.data.insert("implementation".into(), json!(site));
            }
        }
        Ok(Some(value))
    }

    fn function(&mut self, call: &Call<'a>, c: &Rc<Closure<'a>>, cx: &Cx) -> Result<Arg<'a>> {
        c.called.set(true);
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
                    all.extend(others.into_iter().map(|def| {
                        Rc::new(Closure {
                            def,
                            scope: None,
                            this: c.this.clone(),
                            called: Cell::new(true),
                        })
                    }));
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
            c.this.clone(),
            &call.args,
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
        let row = json!({"site":call.link.json(),"via":call.link.via,"candidates":rows,"more":more});
        if !self.candidates.contains(&row) {
            self.candidates.push(row);
        }
    }

    /// Every candidate stays visible. None of them is certain.
    fn alternatives(
        &mut self,
        call: &Call<'a>,
        choice: &Choice<'a>,
        cx: &Cx,
        more: bool,
    ) -> Result<Arg<'a>> {
        let all = &choice.functions;
        self.report(call, all.iter().map(|c| &c.def), more);
        let single = all.len() == 1 && choice.globals.is_empty() && !more;
        let mut out: Option<Arg> = None;
        for (i, c) in all.iter().enumerate().take(6) {
            if c.def.call.body().is_none() {
                continue;
            }
            c.called.set(true);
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
                at: Some((self.live.len() + 1, call.link.column as u32)),
                branch: i,
                of: 0,
            };
            let before = self.path.clone();
            let value = self.enter_call(
                &c.def.clone(),
                c.scope.clone(),
                c.this.clone().or(call.recv.clone()),
                &call.args,
                call.link.clone(),
                &cx.under(guard),
                call.usage,
            )?;
            self.path = before;
            out = Some(match out {
                Some(old) => old.join(value),
                None => value,
            });
        }
        for path in &choice.globals {
            let inner = cx.guarded(format!("{} is {path}", call.text));
            if let Some(value) = self.global(call, path, &inner)? {
                out = Some(match out {
                    Some(old) => old.join(value),
                    None => value,
                });
            }
        }
        if choice.open {
            let inner = cx.guarded(format!("{} is another function", call.text));
            let value = self.unresolved(call, "not every candidate is known", &inner)?;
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
            .map(|def| {
                Rc::new(Closure {
                    def,
                    scope: None,
                    this: call.recv.clone(),
                    called: Cell::new(true),
                })
            })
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

    fn builtin(
        &mut self,
        call: &Call<'a>,
        method: Method,
        kind: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let item = recv.part("[]");
        let iterates = builtin::ITERATORS.contains(&call.name.as_str());
        let mut returned = None;
        for a in &call.args {
            let Val::Func(c) = &a.val else { continue };
            if iterates || matches!(call.name.as_str(), "sort" | "toSorted" | "replace" | "replaceAll") {
                let args = if call.name.starts_with("reduce") {
                    vec![Arg::unknown(), item.clone()]
                } else {
                    vec![item.clone(), Arg::unknown(), recv.clone()]
                };
                returned = Some(self.callback(call, c, &args, &cx.repeated(false), None)?);
            }
        }
        if matches!(method, Method::Array | Method::Collection) {
            let link = call.link.clone();
            let evidence = if matches!(recv.val, Val::Object(_)) {
                "proven"
            } else {
                "inferred"
            };
            let conditional = cx.clone();
            if let Some(step) = self.emit(&conditional, kind, evidence, "built-in writes its receiver", link) {
                step.scope = Some(recv.home);
                step.data.insert("target".into(), json!(call.text.rsplit_once('.').map_or(call.text.as_str(), |x| x.0)));
                if !recv.id.is_empty() {
                    step.data.insert("resource".into(), json!(recv.id));
                }
                if !recv.exact {
                    step.data.insert("alias".into(), json!(true));
                }
            }
            if let Val::Object(Kind::Literal(shape)) = &recv.val {
                shape.open.set(true);
            }
            let keeps = matches!(
                call.name.as_str(),
                "set" | "add" | "push" | "unshift" | "splice" | "fill"
            );
            if keeps && recv.home != Home::Local {
                for a in &call.args {
                    self.release(a, "stored_callback", cx, 0)?;
                }
            }
        }
        let mut fresh = call.fresh();
        if let Some(value) = &returned {
            fresh.extend(value.fresh.iter().cloned());
        }
        let mut out = match builtin::result(&call.name) {
            builtin::Shape::Item => item,
            builtin::Shape::Array => {
                let at = call.link.at();
                Arg::object(
                    Kind::Array,
                    format!("{at}:{}::{}", call.link.column, call.name),
                    Home::Local,
                )
            }
            builtin::Shape::Plain => {
                if matches!(call.name.as_str(), "sort" | "reverse" | "fill" | "set" | "add") {
                    recv
                } else if call.name.starts_with("reduce") {
                    returned.unwrap_or_else(Arg::unknown)
                } else {
                    call.plain()
                }
            }
        };
        out.fresh.extend(fresh);
        Ok(out)
    }

    fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let settled = match call.recv.as_ref().map(|r| &r.val) {
            Some(Val::Object(Kind::Promise(inner))) => (**inner).clone(),
            _ => Arg::unknown(),
        };
        let mut result = settled.clone();
        for (i, a) in call.args.iter().enumerate() {
            let rejected = call.name == "catch" || i == 1;
            let mut inner = if rejected {
                cx.guarded("the promise rejects")
            } else {
                cx.clone()
            };
            if call.usage != Use::Awaited {
                inner.sure = false;
            }
            match &a.val {
                Val::Func(c) => {
                    let input = if rejected {
                        Arg::unknown()
                    } else {
                        settled.clone()
                    };
                    let before = self.path.clone();
                    let value = self.callback(call, c, &[input], &inner, Some("promise"))?;
                    self.path = before;
                    if call.name == "then" && i == 0 {
                        result = value;
                    }
                }
                Val::Any(_) | Val::Unknown => {
                    if !matches!(a.val, Val::Unknown) || a.home == Home::Argument {
                        let link = call.link.clone();
                        self.emit(&inner, "dispatch", "unknown", "promise callback", link);
                    }
                }
                _ => {}
            }
        }
        Ok(promise_of(result))
    }

    fn global(&mut self, call: &Call<'a>, path: &str, cx: &Cx) -> Result<Option<Arg<'a>>> {
        let path = ["globalThis.", "window.", "self.", "global."]
            .iter()
            .find_map(|p| path.strip_prefix(p))
            .unwrap_or(path);
        if path == "require" {
            if let Some(Val::Str(spec)) = call.arg(0).map(|a| &a.val) {
                let importer = call.unit.path.clone();
                return Ok(match self.from_module(&importer, spec, "*", 0)? {
                    Some(found) => Some(self.found(found)?),
                    None => None,
                });
            }
        }
        if let Some(many) = builtin::scheduler(path) {
            self.effect(call, cx, "timer", "inferred", "schedules a callback");
            for a in &call.args {
                match &a.val {
                    Val::Func(_) | Val::Any(_) => {
                        self.release_as(a, "deferred", many, cx, 0)?;
                    }
                    _ => {}
                }
            }
            if let Some(first) = call.arg(0) {
                if first.home == Home::Argument && !matches!(first.val, Val::Func(_)) {
                    let later = cx.deferred("deferred", many);
                    self.effect(call, &later, "dispatch", "unknown", "parameter callback");
                }
            }
            return Ok(Some(call.plain()));
        }
        if call.new {
            let kind = match path {
                "Map" | "WeakMap" => Some((Kind::Map, "map")),
                "Set" | "WeakSet" => Some((Kind::Set, "set")),
                "Array" => Some((Kind::Array, "array")),
                "Promise" => {
                    if let Some(Val::Func(c)) = call.arg(0).map(|a| &a.val) {
                        let settle = Arg::object(Kind::Builtin, "resolve".into(), Home::Local);
                        let before = self.path.clone();
                        self.callback(call, c, &[settle.clone(), settle], cx, None)?;
                        self.path = before;
                    } else {
                        self.escape(call, cx)?;
                    }
                    return Ok(Some(promise_of(Arg {
                        home: Home::Unknown,
                        ..Arg::unknown()
                    })));
                }
                _ => None,
            };
            if let Some((kind, label)) = kind {
                let (line, column) = (call.link.line, call.link.column);
                let mut out = Arg::object(
                    kind,
                    format!("{}:{line}:{column}::{label}", call.unit.path),
                    Home::Local,
                );
                out.fresh = call.fresh();
                return Ok(Some(out));
            }
        }
        let own = self
            .effects(&call.unit)
            .and_then(|e| e.models.get(path))
            .cloned();
        let kind = match builtin::global(path, call.args.len()) {
            Some(kind) => kind.to_owned(),
            None => match own {
                Some(kind) => kind,
                None => return Ok(None),
            },
        };
        match kind.as_str() {
            "" => {
                let mut out = call.plain();
                match path {
                    "Object.keys" | "Object.values" | "Object.entries" | "Array.from"
                    | "Array.of" => {
                        let label = format!("{}:{}::{path}", call.link.at(), call.link.column);
                        out = Arg {
                            fresh: out.fresh,
                            ..Arg::object(Kind::Array, label, Home::Local)
                        };
                        if let Some(Val::Func(c)) = call.arg(1).map(|a| &a.val) {
                            self.callback(call, c, &[], &cx.repeated(false), None)?;
                        }
                    }
                    "Object.freeze" | "Object.seal" => {
                        if let Some(a) = call.arg(0) {
                            out = a.clone();
                        }
                    }
                    "String" | "Number" | "Boolean" => {
                        if let Some(a) = call.arg(0) {
                            out.val = match (&a.val, path) {
                                (Val::Str(s), "String") => Val::Str(s.clone()),
                                (Val::Num(n), "Number") => Val::Num(*n),
                                (_, "Boolean") => {
                                    a.truth().map_or(Val::Object(Kind::Builtin), Val::Bool)
                                }
                                _ => out.val,
                            };
                        }
                    }
                    _ if path.starts_with("Promise.") => {
                        let inner = Arg {
                            fresh: call.fresh(),
                            ..Arg::unknown()
                        };
                        out = promise_of(inner);
                    }
                    "JSON.parse" | "structuredClone" => {
                        out.val = Val::Unknown;
                    }
                    _ => {}
                }
                Ok(Some(out))
            }
            "assign" => {
                let target = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
                if let Val::Object(Kind::Literal(shape)) = &target.val {
                    shape.open.set(true);
                }
                let link = call.link.clone();
                if let Some(step) =
                    self.emit(cx, "mutation.assign", "proven", "writes its first argument", link)
                {
                    step.scope = Some(target.home);
                    step.data.insert("target".into(), json!(target.id));
                    if !target.id.is_empty() {
                        step.data.insert("resource".into(), json!(target.id));
                    }
                }
                Ok(Some(target))
            }
            "network" => {
                self.effect(call, cx, "network", "inferred", "call spelling model");
                self.escape(call, cx)?;
                let mut reply = call.opaque();
                reply.val = Val::Object(Kind::Builtin);
                Ok(Some(promise_of(reply)))
            }
            "log" | "timer" | "process" => {
                self.effect(call, cx, &kind, "inferred", "built-in");
                Ok(Some(call.plain()))
            }
            kind => self.effectful(call, kind, "call spelling model", cx).map(Some),
        }
    }

    fn external(
        &mut self,
        call: &Call<'a>,
        module: &str,
        path: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let sql = match call.arg(0).map(|a| &a.val) {
            Some(Val::Str(s)) => Some(s.as_str()),
            _ => None,
        };
        let result = |call: &Call<'a>| Arg {
            fresh: call.opaque().fresh,
            ..Arg::object(
                Kind::External(module.into(), format!("{path}()")),
                format!("{module}:{path}()"),
                Home::Unknown,
            )
        };
        // Installed packs know more than the built-in table.
        if let Some(kinds) = self.pack(call, module)? {
            for kind in kinds {
                self.effect(call, cx, &kind, "inferred", "installed library model");
            }
            self.escape(call, cx)?;
            return Ok(result(call));
        }
        if let Some(kind) = builtin::package(module, path, sql) {
            let mut out = result(call);
            if kind.is_empty() {
                out.fresh = call.fresh();
            } else {
                let value = self.effectful(call, kind, "import-aware package model", cx)?;
                if matches!(kind, "random" | "transaction") {
                    return Ok(value);
                }
            }
            return Ok(out);
        }
        if call.new {
            // Constructing a client is not a call to the service behind it.
            self.effect(call, cx, "dispatch", "unknown", "external constructor");
            self.escape(call, cx)?;
            let mut out = result(call);
            out.val = Val::Object(Kind::External(module.into(), path.into()));
            return Ok(out);
        }
        if path.contains("()") || path.matches('.').count() > 1 || call.recv.is_some() && path.contains('.') {
            return self
                .unresolved(call, "method of an external object", cx)
                .map(|_| result(call));
        }
        let key = (
            call.unit.path.clone(),
            module.to_owned(),
            path.to_owned(),
        );
        let events = match self.library.get(&key) {
            Some(events) => events.clone(),
            None => {
                let mut events = vec![];
                // One traversal per export. Later calls reuse its evidence.
                self.libraries
                    .follow(&call.unit.path, module, path, vec![], &mut events);
                self.limited |= self.libraries.truncated;
                let events = Rc::new(events);
                self.library.insert(key, events.clone());
                events
            }
        };
        for event in events.iter() {
            let evidence = match strv(event, "evidence") {
                "declared" => "declared",
                "proven" => "proven",
                "unknown" => "unknown",
                _ => "inferred",
            };
            let mut link = call.link.clone();
            let chain = event["chain"].as_array().map_or(&[][..], Vec::as_slice);
            let mut inner = vec![];
            for l in chain {
                inner.push(Link {
                    path: strv(l, "path").into(),
                    line: l["line"].as_u64().unwrap_or(0) as usize,
                    column: l["column"].as_u64().unwrap_or(0) as usize,
                    via: compact(strv(l, "via"), 100),
                    owner: strv(l, "from").into(),
                    bindings: None,
                    target: None,
                });
            }
            link.target = Some(json!({"module":module,"name":path}));
            if let Some(step) = self.emit(
                &Cx {
                    sure: false,
                    ..cx.clone()
                },
                strv(event, "kind"),
                evidence,
                strv(event, "reason"),
                link,
            ) {
                step.chain.extend(inner);
                step.data.insert("module".into(), json!(module));
            }
        }
        self.escape(call, cx)?;
        Ok(result(call))
    }

    fn pack(&mut self, call: &Call<'a>, module: &str) -> Result<Option<Vec<String>>> {
        let graph = self.units.graph;
        let Some(registry) = languages::for_path(graph.modules, &call.unit.path)
            .map(|l| &l.models)
            .filter(|r| r.active())
        else {
            return Ok(None);
        };
        let _ = module;
        let rows = graph.rows("library_model", "", Some((&call.unit.path, "")), 1024)?;
        let site = json!({"path":call.unit.path,"line":call.link.line,"column":call.link.column,
            "detail":call.text});
        let mut events = vec![];
        Ok(registry
            .apply(&rows, &site, graph, &[], &mut events)?
            .then(|| events.iter().map(|e| strv(e, "kind").to_owned()).collect()))
    }

    fn construct(&mut self, call: &Call<'a>, class: Rc<ClassRef<'a>>, cx: &Cx) -> Result<Arg<'a>> {
        let this = Arg::object(
            Kind::Instance(class.clone(), false),
            format!(
                "{}:{}::{}",
                call.link.at(),
                call.link.column,
                class.name
            ),
            Home::Local,
        );
        self.initialize(call, &class, &this, cx, 0)?;
        Ok(this)
    }

    fn initialize(
        &mut self,
        call: &Call<'a>,
        class: &Rc<ClassRef<'a>>,
        this: &Arg<'a>,
        cx: &Cx,
        depth: usize,
    ) -> Result<()> {
        if depth > 6 {
            self.limited = true;
            return Ok(());
        }
        let ctor = constructor(class);
        if ctor.is_none() {
            match self.superclass(class).map(|b| b.val) {
                Some(Val::Class(base)) => self.initialize(call, &base, this, cx, depth + 1)?,
                Some(Val::Object(Kind::External(module, _))) if module != "events" => {
                    self.effect(call, cx, "dispatch", "unknown", "external base constructor");
                }
                _ => {}
            }
        }
        // Field initializers run before the rest of the constructor body.
        let frame = self.outside(&class.unit, false, Some(this.clone()));
        for item in &class.class.body.body {
            if let ClassElement::PropertyDefinition(p) = item {
                let Some(value) = p.value.as_ref().filter(|_| !p.r#static) else {
                    continue;
                };
                let first = self.steps.len();
                self.owner.push(class.name.clone());
                let result = self.expr(&frame, value, cx);
                self.owner.pop();
                result?;
                for step in &mut self.steps[first..] {
                    step.chain.insert(0, call.link.clone());
                }
            }
        }
        if let Some(def) = ctor {
            self.enter_call(
                &def,
                None,
                Some(this.clone()),
                &call.args,
                call.link.clone(),
                cx,
                Use::Discarded,
            )?;
        }
        Ok(())
    }

    fn construct_parent(
        &mut self,
        f: &Rc<Frame<'a>>,
        call: Call<'a>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let this = f.this.clone().unwrap_or_else(Arg::unknown);
        // The class that owns this constructor, not the one being created.
        let owner = self.stack.last().and_then(|(path, at)| {
            let nodes = f.unit.sem.nodes();
            (*path == f.unit.path).then_some(())?;
            nodes.iter().find_map(|n| match n.kind() {
                AstKind::Class(c)
                    if c.body.body.iter().any(|i| {
                        matches!(i, ClassElement::MethodDefinition(m) if m.key.span().start == *at)
                    }) =>
                {
                    Some(c)
                }
                _ => None,
            })
        });
        let Some(owner) = owner.map(|c| self.class_ref(&f.unit, c)) else {
            return Ok(this);
        };
        match self.superclass(&owner).map(|b| b.val) {
            Some(Val::Class(base)) => self.initialize(&call, &base, &this, cx, 1)?,
            Some(Val::Object(Kind::External(..))) => {
                self.effect(&call, cx, "dispatch", "unknown", "external base constructor");
            }
            _ => {}
        }
        Ok(this)
    }

    /// Walk a definition for one call and merge what the caller sees.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enter_call(
        &mut self,
        def: &Rc<Def<'a>>,
        scope: Option<Rc<Frame<'a>>>,
        this: Option<Arg<'a>>,
        args: &[Arg<'a>],
        mut link: Link,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        if self.path.dead.is_some() {
            return Ok(Arg::unknown());
        }
        let id = (def.unit.path.clone(), def.at);
        let (line, column) = def.unit.pos(def.at);
        link.target = Some(json!({"path":def.unit.path,"line":line,"column":column,"name":def.name}));
        link.bindings = bindings(def, args);
        if self.stack.contains(&id) {
            self.emit(cx, "cycle", "inferred", "recursive call", link);
            return Ok(Arg::unknown());
        }
        let Some(body) = def.call.body() else {
            self.emit(cx, "dispatch", "unknown", "declaration without a body", link);
            return Ok(Arg::unknown());
        };
        self.contract(&def.name, cx, link.clone());
        let key = signature(def, scope.as_ref(), this.as_ref(), args);
        let outcome = match self.memo.get(&key) {
            Some(known) => known.clone(),
            None => {
                if self.stack.len() > MAX_DEPTH || self.frames >= MAX_FRAMES {
                    self.limited = true;
                    self.emit(cx, "dispatch", "unknown", "analysis depth limit", link);
                    return Ok(Arg::unknown());
                }
                self.frames += 1;
                let frame = self.enter(def, scope, this);
                self.visited.push(def.clone());
                let steps = std::mem::take(&mut self.steps);
                let inputs = std::mem::take(&mut self.inputs);
                let path = std::mem::take(&mut self.path);
                let handed = std::mem::take(&mut self.handed);
                self.stack.push(id);
                self.owner.push(def.name.clone());
                let result = self
                    .parameters(&frame, def, Some(args), Home::Local, &Cx::default())
                    .and_then(|()| self.body(&frame, &def.call, body, &Cx::default()));
                self.owner.pop();
                self.stack.pop();
                frame.active.set(false);
                let steps = std::mem::replace(&mut self.steps, steps);
                let inputs = std::mem::replace(&mut self.inputs, inputs);
                let path = std::mem::replace(&mut self.path, path);
                self.handed = handed;
                result?;
                let mut value: Option<Arg> = None;
                for next in frame.returns.take() {
                    value = Some(match value {
                        Some(old) => old.join(next),
                        None => next,
                    });
                }
                if path.dead.is_none() && !(def.call.arrow() && expression_body(&def.call)) {
                    let end = Arg::new(Val::Undefined);
                    value = Some(value.map_or(end.clone(), |v| v.join(end)));
                }
                let outcome = Rc::new(Outcome {
                    steps,
                    inputs,
                    value: value.unwrap_or_else(Arg::unknown),
                    diverges: path.dead == Some(Exit::Throw),
                    keep: (frame, args.to_vec()),
                });
                self.memo.insert(key, outcome.clone());
                outcome
            }
        };
        let is_async = def.call.is_async();
        let sure = self.sure(cx);
        let later = def.call.generator();
        let mut suspended = false;
        for step in &outcome.steps {
            if self.steps.len() >= MAX_STEPS {
                self.limited = true;
                break;
            }
            let mut step = step.clone();
            step.chain.insert(0, link.clone());
            let mut guards = cx.guards.clone();
            step.once &= cx.once && !self.path.vague && !self.path.shaky && !later;
            for g in self.path.after.iter().chain(&step.guards) {
                step.once &= push(&mut guards, g);
            }
            step.guards = guards;
            step.sure &= sure && !later;
            step.many |= cx.many;
            step.caught |= cx.caught;
            step.timing = cx.timing.or(step.timing);
            if later {
                step.timing = step.timing.or(Some("iteration"));
            }
            if is_async && usage == Use::Discarded && suspended {
                step.timing = step.timing.or(Some("not awaited"));
            }
            suspended |= step.kind == "await" && step.chain.len() == 2;
            step.transaction = step.transaction.or_else(|| cx.transaction.clone());
            self.steps.push(step);
        }
        for input in &outcome.inputs {
            if self.inputs.len() < 64 && !self.inputs.iter().any(|i| i.id == input.id) {
                self.inputs.push(input.clone());
            }
        }
        if outcome.diverges && !(is_async && usage != Use::Awaited) && !later {
            self.path.dead = Some(Exit::Throw);
        }
        let mut value = outcome.value.clone();
        // Each call creates its own objects.
        let given = |id: &str| args.iter().any(|a| !a.id.is_empty() && id.starts_with(&a.id));
        if value.home == Home::Local && !value.id.is_empty() && !given(&value.id) {
            value.id = format!("{}^{}:{}", value.id, link.line, link.column);
        }
        Ok(if is_async { promise_of(value) } else { value })
    }

    /// The same function was handed out before in this activation. Its steps
    /// are already listed and can now run once more.
    fn released(&mut self, def: &Def<'a>, timing: &'static str) -> bool {
        let known = self.handed.iter().find(|(path, at, when, range)| {
            *path == def.unit.path
                && *at == def.at
                && *when == timing
                && range.end <= self.steps.len()
        });
        let Some((_, _, _, range)) = known.cloned() else {
            return false;
        };
        for step in &mut self.steps[range] {
            step.many = true;
        }
        true
    }

    pub(super) fn release(
        &mut self,
        value: &Arg<'a>,
        timing: &'static str,
        cx: &Cx,
        depth: usize,
    ) -> Result<()> {
        self.release_as(value, timing, true, cx, depth)
    }

    /// Other code may run these functions later, any number of times.
    fn release_as(
        &mut self,
        value: &Arg<'a>,
        timing: &'static str,
        many: bool,
        cx: &Cx,
        depth: usize,
    ) -> Result<()> {
        if depth > 3 {
            return Ok(());
        }
        match &value.val {
            Val::Func(c) => {
                if c.def.call.body().is_none()
                    || self
                        .stack
                        .contains(&(c.def.unit.path.clone(), c.def.at))
                    || self.released(&c.def, timing)
                {
                    return Ok(());
                }
                c.called.set(true);
                let args: Vec<_> = c
                    .def
                    .call
                    .params()
                    .items
                    .iter()
                    .map(|p| {
                        let name = p
                            .pattern
                            .get_binding_identifier()
                            .map_or_else(|| "argument".into(), |id| id.name.to_string());
                        Arg {
                            id: name,
                            home: Home::Unknown,
                            ..Arg::unknown()
                        }
                    })
                    .collect();
                let (line, column) = c.def.unit.pos(c.def.call.span().start);
                let first = self.steps.len();
                let link = Link {
                    path: c.def.unit.path.clone(),
                    line,
                    column,
                    via: format!(
                        "{timing} {}",
                        if c.def.name.is_empty() {
                            "function"
                        } else {
                            &c.def.name
                        }
                    ),
                    owner: self.owner.last().cloned().unwrap_or_default(),
                    bindings: None,
                    target: None,
                };
                let before = self.path.clone();
                self.enter_call(
                    &c.def.clone(),
                    c.scope.clone(),
                    c.this.clone(),
                    &args,
                    link,
                    &cx.deferred(timing, many),
                    Use::Value,
                )?;
                self.path = before;
                let range = first..self.steps.len();
                self.handed.push((c.def.unit.path.clone(), c.def.at, timing, range));
            }
            Val::Any(all) => {
                for c in all.functions.clone() {
                    self.release_as(&Arg::new(Val::Func(c)), timing, many, cx, depth + 1)?;
                }
            }
            Val::Object(Kind::Literal(shape)) => {
                shape.open.set(true);
                let mut props: Vec<_> = shape
                    .props
                    .borrow()
                    .iter()
                    .filter(|(_, v)| {
                        matches!(
                            v.val,
                            Val::Func(_) | Val::Any(_) | Val::Object(Kind::Literal(_))
                        )
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                props.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, value) in props {
                    self.release_as(&value, timing, many, cx, depth + 1)?;
                }
            }
            Val::Object(Kind::Promise(inner)) => {
                self.release_as(&inner.clone(), timing, many, cx, depth + 1)?;
            }
            _ => {}
        }
        Ok(())
    }
}

use builtin::Method;
impl Method {
    fn from(name: &str) -> Self {
        // Dates and typed arrays have setters. Everything else only reads.
        if name.starts_with("set") {
            Self::Collection
        } else {
            Self::Read
        }
    }
}

fn expression_body(call: &Callable) -> bool {
    matches!(call, Callable::Arrow(a) if a.expression)
}

fn promise_of(value: Arg<'_>) -> Arg<'_> {
    if matches!(value.val, Val::Object(Kind::Promise(_))) {
        return value;
    }
    let fresh = value.fresh.clone();
    Arg {
        fresh,
        ..Arg::object(Kind::Promise(Rc::new(value)), String::new(), Home::Local)
    }
}

fn identities<'a>(value: &Arg<'a>, depth: usize, out: &mut Vec<(String, Arg<'a>)>) {
    if depth > 3 {
        return;
    }
    if let Val::Object(Kind::Literal(shape)) = &value.val {
        let props = shape.props.borrow();
        let mut keys: Vec<_> = props.iter().collect();
        keys.sort_by(|a, b| a.0.cmp(b.0));
        for (key, item) in keys {
            if builtin::identity(key) {
                let mut item = item.clone();
                item.exact &= value.exact;
                out.push((key.clone(), item));
            } else {
                identities(item, depth + 1, out);
            }
        }
    }
}

/// Known argument values that the call text does not already show.
fn bindings(def: &Def, args: &[Arg]) -> Option<String> {
    let mut out = vec![];
    for (i, p) in def.call.params().items.iter().enumerate().take(8) {
        let Some(id) = p.pattern.get_binding_identifier() else {
            continue;
        };
        let text = match args.get(i) {
            None => "undefined".into(),
            Some(a) => match &a.val {
                Val::Undefined
                | Val::Null
                | Val::Bool(_)
                | Val::Num(_)
                | Val::Str(_)
                | Val::Func(_) => match a.describe() {
                    Some(text) => compact(&text, 40),
                    None => continue,
                },
                _ => continue,
            },
        };
        out.push(format!("{}={text}", id.name));
    }
    (!out.is_empty()).then(|| compact(&out.join(", "), 120))
}

fn signature<'a>(
    def: &Rc<Def<'a>>,
    scope: Option<&Rc<Frame<'a>>>,
    this: Option<&Arg<'a>>,
    args: &[Arg<'a>],
) -> (String, u32, String) {
    use std::fmt::Write;
    let mut text = format!("{:?}", scope.map(Rc::as_ptr));
    for a in this.into_iter().chain(args) {
        let _ = match &a.val {
            Val::Func(c) => write!(
                text,
                "|f{}:{}:{:?}",
                c.def.unit.path,
                c.def.at,
                c.scope.as_ref().map(Rc::as_ptr)
            ),
            Val::Any(all) => write!(text, "|any{:p}", Rc::as_ptr(all)),
            Val::Class(c) => write!(text, "|c{:p}", Rc::as_ptr(c)),
            Val::Object(kind) => {
                let tag = match kind {
                    Kind::Unknown => "u".into(),
                    Kind::Builtin => "b".into(),
                    Kind::Array => "a".into(),
                    Kind::Map => "m".into(),
                    Kind::Set => "s".into(),
                    Kind::Promise(p) => format!("p{:p}", Rc::as_ptr(p)),
                    Kind::Instance(c, open) => format!("i{}{}{open}", c.unit.path, c.class.span.start),
                    Kind::Interface(u, n) => format!("t{}{n}", u.path),
                    Kind::Literal(shape) => {
                        // Contents may have changed since the last call.
                        let props = shape.props.borrow();
                        let mut keys: Vec<_> = props
                            .iter()
                            .map(|(k, v)| format!("{k}={:?}{:?}", v.describe(), v.fresh))
                            .collect();
                        keys.sort();
                        format!("l{:p}{}{keys:?}", Rc::as_ptr(shape), shape.open.get())
                    }
                    Kind::Namespace(p) => format!("n{p}"),
                    Kind::External(m, n) => format!("e{m}:{n}"),
                };
                write!(text, "|o{tag}")
            }
            Val::Unknown => write!(text, "|?"),
            _ => write!(text, "|{:?}", a.describe()),
        };
        let _ = write!(text, "#{}{}{:?}{:?}", a.id, a.exact, a.home, a.fresh);
    }
    (def.unit.path.clone(), def.at, text)
}
