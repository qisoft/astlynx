//! Entering a function: bindings, reuse of earlier walks and later callbacks.
use super::{calls::Call, resolve::*, walk::Use, *};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn construct(
        &mut self,
        call: &Call<'a>,
        class: Rc<ClassRef<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let this = Arg::object(
            Kind::Instance(class.clone(), false),
            format!("{}:{}::{}", call.link.at(), call.link.column, class.name),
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

    pub(super) fn construct_parent(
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
            nodes.iter().find_map(|n| {
                match n.kind() {
                AstKind::Class(c)
                    if c.body.body.iter().any(|i| {
                        matches!(i, ClassElement::MethodDefinition(m) if m.key.span().start == *at)
                    }) =>
                {
                    Some(c)
                }
                _ => None,
            }
            })
        });
        let Some(owner) = owner.map(|c| self.class_ref(&f.unit, c)) else {
            return Ok(this);
        };
        match self.superclass(&owner).map(|b| b.val) {
            Some(Val::Class(base)) => self.initialize(&call, &base, &this, cx, 1)?,
            Some(Val::Object(Kind::External(..))) => {
                self.effect(
                    &call,
                    cx,
                    "dispatch",
                    "unknown",
                    "external base constructor",
                );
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
        link.target =
            Some(json!({"path":def.unit.path,"line":line,"column":column,"name":def.name}));
        link.bindings = bindings(def, args);
        if self.stack.contains(&id) {
            self.emit(cx, "cycle", "inferred", "recursive call", link);
            return Ok(Arg::unknown());
        }
        let Some(body) = def.call.body() else {
            self.emit(
                cx,
                "dispatch",
                "unknown",
                "declaration without a body",
                link,
            );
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
        let given = |id: &str| {
            args.iter()
                .any(|a| !a.id.is_empty() && id.starts_with(&a.id))
        };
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
    pub(super) fn release_as(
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
                    || self.stack.contains(&(c.def.unit.path.clone(), c.def.at))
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
                self.handed
                    .push((c.def.unit.path.clone(), c.def.at, timing, range));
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

fn expression_body(call: &Callable) -> bool {
    matches!(call, Callable::Arrow(a) if a.expression)
}

pub(super) fn promise_of(value: Arg<'_>) -> Arg<'_> {
    if matches!(value.val, Val::Object(Kind::Promise(_))) {
        return value;
    }
    let fresh = value.fresh.clone();
    Arg {
        fresh,
        ..Arg::object(Kind::Promise(Rc::new(value)), String::new(), Home::Local)
    }
}

pub(super) fn identities<'a>(value: &Arg<'a>, depth: usize, out: &mut Vec<(String, Arg<'a>)>) {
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
                    Kind::Instance(c, open) => {
                        format!("i{}{}{open}", c.unit.path, c.class.span.start)
                    }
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
