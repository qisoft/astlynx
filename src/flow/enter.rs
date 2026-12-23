//! Entering a function: bindings, reuse of earlier walks and later callbacks.
use super::{calls::Call, members::constructor, promise::promise_of, walk::Use, *};

/// Objects inside of objects that a release looks at.
const MAX_LEVELS: usize = 16;

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn construct(
        &mut self,
        call: &Call<'a>,
        class: Rc<ClassRef<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let fields = self.shape();
        let this = Arg::object(
            Kind::Instance(class.clone(), false, Some(fields)),
            format!("{}:{}::{}", call.link.at(), call.link.column, class.name),
            Home::Local,
        );
        // Its fields can keep any of them.
        let fresh = call.args.iter().flat_map(Arg::sources).collect();
        let this = Arg { fresh, ..this };
        let other = self.initialize(call, &class, &this, cx, 0)?;
        Ok(replaced_by(this, other))
    }

    /// `new` with a plain function. Its prototype is not followed.
    pub(super) fn construct_by(
        &mut self,
        call: &Call<'a>,
        c: &Rc<Closure<'a>>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let shape = self.shape();
        let id = format!("{}:{}::{}", call.link.at(), call.link.column, c.def.name);
        let this = Arg::object(Kind::Literal(shape.clone()), id, Home::Local);
        let args = c.given(&call.args);
        let given = Some(this.clone());
        let link = call.link.clone();
        let usage = Use::Discarded;
        let scope = c.scope.clone();
        let value = self.enter_call(&c.def, scope, given, &args, link, cx, usage)?;
        shape.publish();
        Ok(replaced_by(this.clone(), constructed(value, &this)))
    }

    fn initialize(
        &mut self,
        call: &Call<'a>,
        class: &Rc<ClassRef<'a>>,
        this: &Arg<'a>,
        cx: &Cx,
        depth: usize,
    ) -> Result<Option<Arg<'a>>> {
        let id = (class.unit.path.clone(), class.class.span.start);
        if self.building.contains(&id) {
            let link = call.link.clone();
            self.emit(cx, "cycle", "inferred", "recursive construction", link);
            return Ok(None);
        }
        if depth > 6 || self.building.len() > MAX_DEPTH {
            self.limited = true;
            return Ok(None);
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
    ) -> Result<Option<Arg<'a>>> {
        let ctor = constructor(class);
        let mut other = None;
        if ctor.is_none() {
            match self.superclass(class).map(|b| b.val) {
                Some(Val::Class(base)) => {
                    other = self.initialize(call, &base, this, cx, depth + 1)?;
                }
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
            let value = self.enter_call(
                &def,
                None,
                Some(this.clone()),
                &call.args,
                call.link.clone(),
                cx,
                Use::Discarded,
            )?;
            if !self.path.dead {
                other = constructed(value, this);
            }
        }
        Ok(other)
    }

    /// Initializers of the instance fields that a class declares itself.
    fn fields(
        &mut self,
        class: &Rc<ClassRef<'a>>,
        this: &Arg<'a>,
        link: &Link,
        cx: &Cx,
    ) -> Result<()> {
        let scope = class.scope.clone();
        let frame = self.frame(0, &class.unit, scope, Some(this.clone()), false);
        for item in &class.class.body.body {
            if let ClassElement::PropertyDefinition(p) = item {
                let Some(value) = p.value.as_ref().filter(|_| !p.r#static) else {
                    continue;
                };
                let first = self.steps.len();
                self.owner.push(class.name.clone());
                let result = self.expr(&frame, value, cx);
                self.owner.pop();
                let held = result?;
                if resolve::callable(value).is_none() {
                    self.write_field(this, Some(&class.unit.key(&p.key)), &held, cx);
                }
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
            Some(Val::Class(base)) => {
                if self.initialize(&call, &base, &this, cx, 1)?.is_some() {
                    let reason = "the base constructor returns another object";
                    self.effect(&call, cx, "dispatch", "unknown", reason);
                }
            }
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
        link: Link,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        if self.path.dead {
            return Ok(Arg::unknown());
        }
        if def.call.generator() {
            // Its body runs with the iteration, if there is one.
            let around = std::mem::replace(&mut self.overlaps, true);
            let out = self.again(|e| e.follow_call(def, scope, this, args, link, cx, usage));
            self.overlaps = around;
            return out;
        }
        self.follow_call(def, scope, this, args, link, cx, usage)
    }

    #[allow(clippy::too_many_arguments)]
    fn follow_call(
        &mut self,
        def: &Rc<Def<'a>>,
        scope: Option<Rc<Frame<'a>>>,
        this: Option<Arg<'a>>,
        args: &[Arg<'a>],
        mut link: Link,
        cx: &Cx,
        usage: Use,
    ) -> Result<Arg<'a>> {
        let scope = scope.or_else(|| def.class.as_ref()?.scope.clone());
        let id = (def.unit.path.clone(), def.at);
        let (line, column) = def.unit.pos(def.at);
        link.target =
            Some(json!({"path":def.unit.path,"line":line,"column":column,"name":def.name}));
        link.bindings = bindings(def, args);
        if self.stack.contains(&id) {
            self.emit(cx, "cycle", "inferred", "recursive call", link);
            self.recursive.insert(id);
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
        let around = self.overlaps;
        self.overlaps |= matches!(usage, Use::Value | Use::Discarded);
        let state = format!(
            "{} {} {} {control:?}",
            self.epoch, self.here.era, self.overlaps
        );
        let key = signature(def, scope.as_ref(), this.as_ref(), args, state);
        // Decisions of a repeated call are made anew.
        let mut shift = 0;
        let known = key.as_ref().and_then(|k| self.memo.get(k)).cloned();
        let taken = known.as_ref().map_or(0, |known| known.ids.len());
        if self.activations.saturating_add(taken) > MAX_ACTIVATIONS {
            // Repeated calls of repeated calls multiply their decisions.
            self.limited = true;
            self.overlaps = around;
            self.emit(cx, "dispatch", "unknown", "analysis depth limit", link);
            return Ok(Arg::unknown());
        }
        let outcome = match known {
            Some(known) => {
                shift = self.activations + 1 - known.ids.start;
                self.activations += taken;
                self.recall(&known);
                known
            }
            None => {
                if self.stack.len() > MAX_DEPTH || self.frames >= MAX_FRAMES {
                    self.limited = true;
                    self.overlaps = around;
                    self.emit(cx, "dispatch", "unknown", "analysis depth limit", link);
                    return Ok(Arg::unknown());
                }
                self.frames += 1;
                let first = self.activations + 1;
                let frame = self.enter(def, scope, this);
                let here = self.here;
                self.here.frame = frame.id;
                if !(self.path.sure() && cx.sure) || cx.many {
                    // The caller can go on without this call.
                    self.here.region = frame.id;
                }
                let before = self.visited.len();
                self.visited.push(def.clone());
                let steps = std::mem::take(&mut self.steps);
                let inputs = std::mem::take(&mut self.inputs);
                let path = Path::under(control.clone());
                let path = std::mem::replace(&mut self.path, path);
                let handed = std::mem::take(&mut self.handed);
                let risks = std::mem::take(&mut self.risks);
                self.stack.push(id.clone());
                self.owner.push(def.name.clone());
                let gates = std::mem::take(&mut self.gates);
                let pending = std::mem::take(&mut self.pending);
                let touches = std::mem::take(&mut self.touches);
                let result = self.parameters(&frame, def, Some(args), &[], &Cx::default());
                let begun = self.steps.len();
                let refuses = (!self.risks.is_empty(), self.ends());
                let result =
                    result.and_then(|()| self.body(&frame, &def.call, body, &Cx::default()));
                let diverges = self.ends();
                self.meanwhile(|_| true);
                let pending = std::mem::replace(&mut self.pending, pending);
                let touches = std::mem::replace(&mut self.touches, touches);
                self.gates = gates;
                self.here = here;
                self.owner.pop();
                self.stack.pop();
                frame.active.set(false);
                let mut steps = std::mem::replace(&mut self.steps, steps);
                if self.recursive.remove(&id) {
                    // An inner call runs all of them once more.
                    steps.iter_mut().for_each(|s| s.many = true);
                }
                let inputs = std::mem::replace(&mut self.inputs, inputs);
                let path = std::mem::replace(&mut self.path, path);
                self.handed = handed;
                let risks = std::mem::replace(&mut self.risks, risks);
                result?;
                let mut returns = frame.returns.take();
                let bare = def.call.arrow() && expression_body(&def.call);
                if !(path.dead || bare) {
                    returns.push((Arg::new(Val::Undefined), path.control()));
                }
                let value = returned(returns, &control);
                // Every call of a factory makes objects of its own.
                // A walk that met an active function has not followed it.
                let key = key.filter(|_| !creates(&value) && self.recursive.is_empty());
                let outcome = Rc::new(Outcome {
                    steps,
                    inputs,
                    value,
                    diverges,
                    ids: first..self.activations + 1,
                    keep: (frame, args.to_vec()),
                    visited: self.visited[before..].to_vec(),
                    risk: risks.first().copied(),
                    begun,
                    refuses,
                    pending: pending.into_iter().map(|p| (p.promises, p.group)).collect(),
                    touches,
                    quiet: Cell::new(self.silent > 0),
                });
                if let Some(key) = key {
                    self.memo.insert(key, outcome.clone());
                }
                outcome
            }
        };
        self.overlaps = around;
        let sure = self.sure(cx);
        let generator = def.call.generator();
        // Its parameters fail in the call itself.
        let is_async = def.call.is_async() && !generator;
        let mut suspended = false;
        // Only an await in the surrounding code sees a rejection.
        let awaited = matches!(usage, Use::Awaited | Use::Joined);
        // Nobody here sees a rejection, so a failure only ends the call.
        let swallowed = is_async && matches!(usage, Use::Discarded | Use::Value | Use::Settled);
        let mut failing = false;
        // Each call creates its own objects.
        let mut value = outcome.value.clone();
        let promised = value.id.clone();
        let given = |id: &str| {
            args.iter()
                .any(|a| !a.id.is_empty() && id.starts_with(&a.id))
        };
        if value.home == Home::Local && !value.id.is_empty() && !given(&value.id) {
            value.id = format!("{}^{}:{}", value.id, link.line, link.column);
        }
        // The promise that its failures reject if nobody awaits it here.
        let promise = match (awaited || usage == Use::Settled, is_async) {
            (true, _) => String::new(),
            (_, true) => format!("{}:{}::promise", link.at(), link.column),
            _ => value.id.clone(),
        };
        let first = self.steps.len();
        let risk = outcome.risk;
        // What follows its first suspension runs in turn with the code after
        // the call until somebody waits for the promise.
        let given_promise = matches!(outcome.value.val, Val::Object(Kind::Promise(..)));
        let stored = usage == Use::Value && !generator && (is_async || given_promise);
        let mut late = vec![];
        let to = carry::Taken {
            inside: &promised,
            outside: &promise,
            settled: usage == Use::Settled,
        };
        let mut touches = outcome.touches.iter().peekable();
        for (i, step) in outcome.steps.iter().enumerate() {
            while let Some((_, touch)) = touches.next_if(|(at, _)| *at <= i) {
                self.touched(touch, &to, cx);
            }
            if self.steps.len() >= MAX_STEPS {
                self.limited = true;
                break;
            }
            let mut step = step.clone();
            step.era = self.here.era;
            let later = generator && i >= outcome.begun;
            // Whether it is over when the call is. A promise that the call
            // returns counts as a part of it.
            let within = (step.timing.is_none() || step.returned)
                && !later
                && !outcome.pending.iter().any(|(ids, group)| {
                    !ids.contains(&promised) && step.groups.contains(&(*group, control::LATE))
                });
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
            if std::mem::take(&mut step.returned) {
                match usage {
                    Use::Returned => step.returned = true,
                    // It is over before the caller goes on.
                    Use::Awaited | Use::Joined | Use::Settled => step.timing = None,
                    _ => {}
                }
            }
            // The handler of the caller is gone when a later callback fails.
            let now = matches!(step.timing, None | Some("iteration"));
            let carried = !step.promises.is_empty();
            let own = step.promises.remove(&promised);
            if !carried || own.is_some() {
                let rejects = is_async || carried;
                let seen = awaited || !rejects;
                let inside = own == Some(Carry::Inside) || step.caught && !carried;
                if (now && rejects || carried) && !promise.is_empty() {
                    let next = match inside {
                        true => Carry::Inside,
                        false => own.unwrap_or(Carry::Open),
                    };
                    step.promises.insert(promise.clone(), next);
                } else if now && !inside {
                    step.caught = cx.caught && seen || rejects && usage == Use::Settled;
                    match step.caught {
                        true => step.caught = !step.unhandled(),
                        // An earlier handler does not help whoever waits again.
                        false => step.promises.clear(),
                    }
                }
            }
            step.timing = cx.timing.or(step.timing);
            if later {
                step.timing = step.timing.or(Some("iteration"));
            }
            failing |= risk.is_some_and(|r| r <= i);
            // A call inside may have suspended before this one did.
            let after = suspended || step.late;
            if swallowed && (after || failing) {
                // The caller may also return before the promise settles.
                (step.sure, step.once) = (false, false);
                if after && usage == Use::Discarded {
                    step.timing = step.timing.or(Some("not awaited"));
                }
            }
            if stored && if is_async { after } else { step.late } {
                late.push(self.steps.len());
            }
            step.late |= is_async && suspended;
            if step.kind == "await" && step.chain.len() == 2 && !later {
                if awaited && !suspended {
                    self.give_way(self.steps.len() + 1);
                }
                suspended = true;
            }
            failing |= step.timing.is_none() && summary::can_fail(&step.kind);
            if within && (!is_async || usage != Use::Discarded) {
                step.transaction = step.transaction.or_else(|| cx.transaction.clone());
            }
            self.steps.push(step);
        }
        for (_, touch) in touches {
            self.touched(touch, &to, cx);
        }
        if !swallowed && (!generator || outcome.refuses.0) {
            self.risks.extend(risk.map(|r| first + r));
        }
        if !late.is_empty() {
            let group = self.activation();
            for i in late {
                self.steps[i].groups.push((group, control::LATE));
            }
            self.wait_for(vec![promise.clone()], group, false);
        }
        for (ids, group) in &outcome.pending {
            // An await of the call waits for the promise that it returns.
            let own = ids.contains(&promised);
            if !(own && (awaited || usage == Use::Settled)) {
                let named = |id: &String| if *id == promised { &promise } else { id }.clone();
                let ids = ids.iter().map(named).collect();
                self.wait_for(ids, group + shift, awaited && suspended);
            }
        }
        for input in &outcome.inputs {
            self.influence(input);
        }
        let fails = match generator {
            true => outcome.refuses.1,
            false => outcome.diverges,
        };
        match fails.filter(|_| !is_async) {
            Some(Fate::Never) => self.path.dead = true,
            Some(_) => self.path.leave(Exit::Throw),
            None => {}
        }
        if generator {
            // The call only gives an iterator. Its return value ends the last
            // round.
            let mut value = Arg::object(Kind::Unknown, String::new(), Home::Local);
            value.fresh.clone_from(&outcome.value.fresh);
            return Ok(value);
        }
        // The promise of an async function takes over another one only later.
        let rejected = match is_async {
            true => !suspended && fails == Some(Fate::Rejects),
            false => self.rejected.contains(&promised),
        };
        if rejected {
            self.rejected.insert(promise.clone());
        }
        Ok(match is_async {
            true => {
                let fate = fails.unwrap_or_else(|| value.fate().doubted());
                Arg {
                    id: promise,
                    ..promise_of(value, fate)
                }
            }
            false => value,
        })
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
        if depth > MAX_LEVELS {
            self.limited |= value.callable() || matches!(value.val, Val::Object(_));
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
                        Arg::stored(name, Home::Unknown)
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
                let risks = self.risks.len();
                self.again(|e| {
                    e.enter_call(
                        &c.def,
                        c.scope.clone(),
                        c.handed_receiver(),
                        &args,
                        link,
                        &cx.deferred(timing, many),
                        Use::Value,
                    )
                })?;
                self.path = before;
                self.risks.truncate(risks);
                let range = first..self.steps.len();
                self.handed.push((c.clone(), timing, range));
            }
            Val::Any(all) => {
                for c in all.functions.clone() {
                    self.release_as(&Arg::new(Val::Func(c)), timing, many, cx, depth + 1)?;
                }
            }
            Val::Object(
                Kind::Literal(shape) | Kind::Array(shape) | Kind::Map(shape) | Kind::Set(shape),
            ) => {
                if !self.releasing.insert(Rc::as_ptr(shape)) {
                    return Ok(());
                }
                if !shape.is_open() {
                    shape.publish();
                    self.epoch += 1;
                }
                for (_, value) in shape.entries() {
                    self.release_as(&value, timing, many, cx, depth + 1)?;
                }
            }
            Val::Object(Kind::Promise(inner, _)) => {
                self.release_as(&inner.clone(), timing, many, cx, depth + 1)?;
            }
            Val::Object(Kind::Instance(..)) => self.publish(value),
            Val::Object(Kind::Either(all)) => {
                for part in all.iter() {
                    self.release_as(part, timing, many, cx, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// What a constructor returns instead of the new object. Anything else than an
/// object is ignored.
fn constructed<'a>(value: Arg<'a>, this: &Arg<'a>) -> Option<Arg<'a>> {
    let ignored = value.constant() && !matches!(value.val, Val::Func(_) | Val::Class(_));
    (!(ignored || value.identical(this))).then_some(value)
}

/// An object that the constructor returns takes the place of the new one.
fn replaced_by<'a>(this: Arg<'a>, other: Option<Arg<'a>>) -> Arg<'a> {
    match other {
        Some(other) if matches!(other.val, Val::Object(_)) && other.exact => other,
        Some(other) => this.join(other),
        None => this,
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
        Val::Any(_) | Val::Object(Kind::Request(_) | Kind::Either(_)) => true,
        Val::Object(Kind::Promise(inner, _)) => creates(inner),
        _ => value.state().is_some(),
    }
}

fn expression_body(call: &Callable) -> bool {
    matches!(call, Callable::Arrow(a) if a.expression)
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
    if let Some(this) = this {
        describe(this, &mut text)?;
    }
    text.push('(');
    for a in args {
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
            let at = (&c.def.unit.path, c.def.at, c.bind, scope.map(Rc::as_ptr));
            let _ = write!(text, "|f{at:?}{}(", versions(scope));
            if let Some(this) = &c.this {
                describe(this, text)?;
            }
            text.push(';');
            for part in &c.bound {
                describe(part, text)?;
            }
            write!(text, ")")
        }
        Val::Any(all) => write!(text, "|any{:p}", Rc::as_ptr(all)),
        Val::Class(c) => {
            let scope = c.scope.as_ref();
            let at = (c.class.span.start, scope.map(Rc::as_ptr));
            write!(text, "|c{}{at:?}{}", c.unit.path, versions(scope))
        }
        Val::Object(kind) => {
            let tag = match kind {
                Kind::Unknown => "u".into(),
                Kind::Builtin => "b".into(),
                Kind::Array(items) => format!("a{:p}", Rc::as_ptr(items)),
                Kind::Map(items) => format!("m{:p}", Rc::as_ptr(items)),
                Kind::Set(items) => format!("s{:p}", Rc::as_ptr(items)),
                Kind::Promise(p, fate) => format!("p{:p}{fate:?}", Rc::as_ptr(p)),
                Kind::Settle(state, rejects) => format!("x{:p}{rejects}", Rc::as_ptr(state)),
                Kind::Instance(c, open, fields) => {
                    let scope = c.scope.as_ref();
                    let fields = fields.as_ref().map(Rc::as_ptr);
                    let at = (c.class.span.start, open, fields, scope.map(Rc::as_ptr));
                    format!("i{}{at:?}{}", c.unit.path, versions(scope))
                }
                Kind::Interface(u, n) => format!("t{}{n}", u.path),
                Kind::Literal(shape) => format!("l{:p}", Rc::as_ptr(shape)),
                Kind::Request(shape) => format!("r{:p}", Rc::as_ptr(shape)),
                Kind::Headers(shape) => format!("h{:p}", Rc::as_ptr(shape)),
                Kind::Either(all) => format!("y{:p}", Rc::as_ptr(all)),
                Kind::Namespace(p) => format!("n{p}"),
                Kind::External(m, n) => format!("e{m}:{n}"),
            };
            write!(text, "|o{tag}")
        }
        Val::Unknown => write!(text, "|?"),
        _ => write!(text, "|{:?}", a.describe()),
    };
    let _ = write!(
        text,
        "#{}{}{}{:?}{:?}",
        a.id, a.exact, a.present, a.home, a.fresh
    );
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
