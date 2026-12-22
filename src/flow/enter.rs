//! Entering a function: bindings, reuse of earlier walks and later callbacks.
use super::{calls::Call, members::constructor, walk::Use, *};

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
        let id = (class.unit.path.clone(), class.class.span.start);
        if self.building.contains(&id) {
            let link = call.link.clone();
            self.emit(cx, "cycle", "inferred", "recursive construction", link);
            return Ok(());
        }
        if depth > 6 || self.building.len() > MAX_DEPTH {
            self.limited = true;
            return Ok(());
        }
        self.building.push(id);
        let result = self.build(call, class, this, cx, depth);
        self.building.pop();
        result
    }

    fn build(
        &mut self,
        call: &Call<'a>,
        class: &Rc<ClassRef<'a>>,
        this: &Arg<'a>,
        cx: &Cx,
        depth: usize,
    ) -> Result<()> {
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
        // With a base class the fields follow the call of super.
        if ctor.is_none() || class.class.super_class.is_none() {
            self.fields(class, this, &call.link, cx)?;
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

    /// Initializers of the instance fields that a class declares itself.
    fn fields(
        &mut self,
        class: &Rc<ClassRef<'a>>,
        this: &Arg<'a>,
        link: &Link,
        cx: &Cx,
    ) -> Result<()> {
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
                    step.chain.insert(0, link.clone());
                }
            }
        }
        Ok(())
    }

    pub(super) fn construct_parent(
        &mut self,
        f: &Rc<Frame<'a>>,
        call: Call<'a>,
        site: Span,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let this = f.this.clone().unwrap_or_else(Arg::unknown);
        // The class that owns this constructor, not the one being created.
        let Some((owner, _)) = self.lexical_class(&f.unit, site) else {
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
        self.fields(&owner, &this, &call.link, cx)?;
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
        if self.path.dead {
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
        // What decides about this call decides about its writes as well.
        let control = self.path.written();
        let state = format!("{} {} {control:?}", self.epoch, self.later > 0);
        let key = signature(def, scope.as_ref(), this.as_ref(), args, state);
        // Decisions of a repeated call are made anew.
        let mut shift = 0;
        let outcome = match key.as_ref().and_then(|k| self.memo.get(k)).cloned() {
            Some(known) => {
                shift = self.activations + 1 - known.ids.start;
                self.activations += known.ids.len();
                self.recall(&known);
                known
            }
            None => {
                if self.stack.len() > MAX_DEPTH || self.frames >= MAX_FRAMES {
                    self.limited = true;
                    self.emit(cx, "dispatch", "unknown", "analysis depth limit", link);
                    return Ok(Arg::unknown());
                }
                self.frames += 1;
                let first = self.activations + 1;
                let frame = self.enter(def, scope, this);
                let before = self.visited.len();
                self.visited.push(def.clone());
                let steps = std::mem::take(&mut self.steps);
                let inputs = std::mem::take(&mut self.inputs);
                let path = Path::under(control.clone());
                let path = std::mem::replace(&mut self.path, path);
                let handed = std::mem::take(&mut self.handed);
                self.stack.push(id);
                self.owner.push(def.name.clone());
                let gates = std::mem::take(&mut self.gates);
                let result = self
                    .parameters(&frame, def, Some(args), &[], &Cx::default())
                    .and_then(|()| self.body(&frame, &def.call, body, &Cx::default()));
                self.gates = gates;
                self.owner.pop();
                self.stack.pop();
                frame.active.set(false);
                let steps = std::mem::replace(&mut self.steps, steps);
                let inputs = std::mem::replace(&mut self.inputs, inputs);
                let path = std::mem::replace(&mut self.path, path);
                self.handed = handed;
                result?;
                let mut returns = frame.returns.take();
                let bare = def.call.arrow() && expression_body(&def.call);
                if !(path.dead || bare) {
                    returns.push((Arg::new(Val::Undefined), path.control()));
                }
                let value = returned(returns, &control);
                // Every call of a factory makes objects of its own.
                let key = key.filter(|_| !creates(&value));
                let outcome = Rc::new(Outcome {
                    steps,
                    inputs,
                    value,
                    diverges: path.fails(),
                    ids: first..self.activations + 1,
                    keep: (frame, args.to_vec()),
                    visited: self.visited[before..].to_vec(),
                    quiet: Cell::new(self.silent > 0),
                });
                if let Some(key) = key {
                    self.memo.insert(key, outcome.clone());
                }
                outcome
            }
        };
        let is_async = def.call.is_async();
        let sure = self.sure(cx);
        let later = def.call.generator();
        let mut suspended = false;
        // Only an await in the surrounding code sees a rejection.
        let settled = !is_async || matches!(usage, Use::Awaited | Use::Joined);
        // Nobody here sees a rejection, so a failure only ends the call.
        let swallowed = is_async && matches!(usage, Use::Discarded | Use::Value | Use::Settled);
        let mut failing = false;
        for step in &outcome.steps {
            if self.steps.len() >= MAX_STEPS {
                self.limited = true;
                break;
            }
            let mut step = step.clone();
            step.chain.insert(0, link.clone());
            let mut guards = cx.guards.clone();
            step.once &= cx.once && !self.path.vague && !later;
            for g in &self.path.after {
                step.once &= push(&mut guards, g);
            }
            for g in &step.guards {
                let mut g = g.clone();
                if let Some((id, _)) = &mut g.at {
                    if outcome.ids.contains(id) {
                        *id += shift;
                    }
                }
                step.once &= push(&mut guards, &g);
            }
            step.guards = guards;
            for (group, _) in &mut step.groups {
                *group += if outcome.ids.contains(group) {
                    shift
                } else {
                    0
                };
            }
            step.sure &= sure && !later;
            step.many |= cx.many;
            step.caught |= cx.caught && settled || is_async && usage == Use::Settled;
            step.timing = cx.timing.or(step.timing);
            if later {
                step.timing = step.timing.or(Some("iteration"));
            }
            if swallowed && (suspended || failing) {
                // The caller may also return before the promise settles.
                (step.sure, step.once) = (false, false);
                if suspended && usage == Use::Discarded {
                    step.timing = step.timing.or(Some("not awaited"));
                }
            }
            step.late |= is_async && suspended;
            suspended |= step.kind == "await" && step.chain.len() == 2;
            failing |= step.timing.is_none() && summary::can_fail(&step.kind);
            if !is_async || usage != Use::Discarded {
                step.transaction = step.transaction.or_else(|| cx.transaction.clone());
            }
            self.steps.push(step);
        }
        for input in &outcome.inputs {
            if self.inputs.len() < 64 && !self.inputs.iter().any(|i| i.id == input.id) {
                self.inputs.push(input.clone());
            }
        }
        if outcome.diverges && !later {
            match usage {
                _ if !is_async => self.path.leave(Exit::Throw),
                Use::Awaited => self.path.leave(Exit::Throw),
                // The other calls of the list have started as well.
                Use::Joined => self.rejected += 1,
                _ => {}
            }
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
    fn released(&mut self, code: &Rc<Closure<'a>>, timing: &'static str) -> bool {
        let known = self.handed.iter().find(|(other, when, range)| {
            other.same(code) && *when == timing && range.end <= self.steps.len()
        });
        let Some((_, _, range)) = known.cloned() else {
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
        if depth == 0 {
            self.releasing.clear();
        }
        match &value.val {
            Val::Func(c) => {
                if c.def.call.body().is_none()
                    || self.stack.contains(&(c.def.unit.path.clone(), c.def.at))
                    || self.released(c, timing)
                {
                    return Ok(());
                }
                let mut args: Vec<_> = c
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
                for (known, arg) in c.bound.iter().zip(&mut args) {
                    arg.clone_from(known);
                }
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
                self.later += 1;
                let result = self.enter_call(
                    &c.def.clone(),
                    c.scope.clone(),
                    c.this.clone(),
                    &args,
                    link,
                    &cx.deferred(timing, many),
                    Use::Value,
                );
                self.later -= 1;
                result?;
                self.path = before;
                let range = first..self.steps.len();
                self.handed.push((c.clone(), timing, range));
            }
            Val::Any(all) => {
                for c in all.functions.clone() {
                    self.release_as(&Arg::new(Val::Func(c)), timing, many, cx, depth + 1)?;
                }
            }
            Val::Object(Kind::Literal(shape)) => {
                if !self.releasing.insert(Rc::as_ptr(shape)) {
                    return Ok(());
                }
                if !shape.is_open() {
                    shape.publish();
                    self.epoch += 1;
                }
                for (_, value) in shape.entries() {
                    if matches!(
                        value.val,
                        Val::Func(_) | Val::Any(_) | Val::Object(Kind::Literal(_))
                    ) {
                        self.release_as(&value, timing, many, cx, depth + 1)?;
                    }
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

/// The value of a call, with what decided between different returns.
fn returned<'a>(all: Vec<(Arg<'a>, BTreeSet<String>)>, known: &BTreeSet<String>) -> Arg<'a> {
    let same = all.windows(2).all(|w| w[0].0.identical(&w[1].0));
    let mut control = BTreeSet::new();
    let mut value: Option<Arg> = None;
    for (next, fresh) in all {
        control.extend(fresh);
        value = Some(match value {
            Some(old) => old.join(next),
            None => next,
        });
    }
    let mut value = value.unwrap_or_else(Arg::unknown);
    if !same {
        value.fresh.extend(control.difference(known).cloned());
    }
    value
}

/// The value may be, or lead to, an object that this call has made.
fn creates(value: &Arg) -> bool {
    match &value.val {
        Val::Func(c) => c.scope.is_some(),
        Val::Any(_) | Val::Object(Kind::Literal(_) | Kind::Request(_)) => true,
        Val::Object(Kind::Promise(inner)) => creates(inner),
        _ => false,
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

/// Identity keys in an argument. The flag tells whether they are always sent.
pub(super) fn identities<'a>(
    value: &Arg<'a>,
    always: bool,
    seen: &mut Vec<*const Shape<'a>>,
    out: &mut Vec<(String, Arg<'a>, bool)>,
) {
    if let Val::Object(Kind::Literal(shape) | Kind::Request(shape)) = &value.val {
        if seen.len() > 64 || seen.contains(&Rc::as_ptr(shape)) {
            return;
        }
        seen.push(Rc::as_ptr(shape));
        for (key, item) in shape.entries() {
            if builtin::identity(&key) {
                out.push((key, item, always && value.exact));
            } else {
                identities(&item, always && value.exact, seen, out);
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
            _ if args.iter().take(i + 1).any(|a| matches!(a.val, Val::Rest)) => continue,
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

/// What a call can see. A walk with the same key has the same outcome. None if
/// the description grows too long to be worth a comparison.
fn signature<'a>(
    def: &Rc<Def<'a>>,
    scope: Option<&Rc<Frame<'a>>>,
    this: Option<&Arg<'a>>,
    args: &[Arg<'a>],
    state: String,
) -> Option<(String, u32, String)> {
    let mut text = format!("{state}{:?}{}", scope.map(Rc::as_ptr), versions(scope));
    for a in this.into_iter().chain(args) {
        describe(a, &mut text)?;
    }
    Some((def.unit.path.clone(), def.at, text))
}

/// Objects and functions count by address. Their contents change only with the
/// epoch.
fn describe(a: &Arg, text: &mut String) -> Option<()> {
    use std::fmt::Write;
    let _ = match &a.val {
        Val::Func(c) => {
            let scope = c.scope.as_ref();
            let at = (&c.def.unit.path, c.def.at, c.fixed, scope.map(Rc::as_ptr));
            let _ = write!(text, "|f{at:?}{}(", versions(scope));
            for part in c.this.iter().chain(&c.bound) {
                describe(part, text)?;
            }
            write!(text, ")")
        }
        Val::Any(all) => write!(text, "|any{:p}", Rc::as_ptr(all)),
        Val::Class(c) => write!(text, "|c{}{}", c.unit.path, c.class.span.start),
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
                Kind::Literal(shape) => format!("l{:p}", Rc::as_ptr(shape)),
                Kind::Request(shape) => format!("r{:p}", Rc::as_ptr(shape)),
                Kind::Namespace(p) => format!("n{p}"),
                Kind::External(m, n) => format!("e{m}:{n}"),
            };
            write!(text, "|o{tag}")
        }
        Val::Unknown => write!(text, "|?"),
        _ => write!(text, "|{:?}", a.describe()),
    };
    let _ = write!(text, "#{}{}{:?}{:?}", a.id, a.exact, a.home, a.fresh);
    (text.len() < 4 * MAX_TEXT).then_some(())
}

/// Reassignments that a function can see through its captured names.
fn versions(scope: Option<&Rc<Frame>>) -> String {
    let mut out = String::new();
    let mut at = scope.cloned();
    while let Some(frame) = at {
        out.push_str(&format!(",{}", frame.version.get()));
        at = frame.parent.clone();
    }
    out
}
