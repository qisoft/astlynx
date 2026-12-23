//! What platform objects and installed packages do.
use super::{builtin::Method, calls::Call, promise::promise_of, walk::Use, *};

/// Functions of the platform that throw for some values.
fn throwing(path: &str, args: &[Arg]) -> bool {
    match path {
        "JSON.parse" | "decodeURI" | "decodeURIComponent" | "BigInt" | "atob" | "URL"
        | "RegExp" | "structuredClone" => true,
        // Only an object can contain itself.
        "JSON.stringify" => {
            let plain = |a: &Arg| a.constant() || matches!(a.val, Val::Object(Kind::Builtin));
            !args.first().is_none_or(plain)
        }
        _ => false,
    }
}

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn builtin(
        &mut self,
        call: &Call<'a>,
        method: Method,
        kind: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let map = matches!(recv.val, Val::Object(Kind::Map(_)));
        let (item, key) = match map {
            true => self.entry(&recv),
            false => (self.element(&recv, None), Arg::unknown()),
        };
        let reduces = matches!(call.name.as_str(), "reduce" | "reduceRight");
        if reduces && call.args.len() == 1 && !matches!(call.args[0].val, Val::Rest) {
            // Without a start value an empty list is an error.
            if self.visited(&recv, &call.name).1 == 0 {
                let link = call.link.clone();
                let reason = "reduce of an empty list without a start value";
                self.emit(cx, "error", "inferred", reason, link);
                self.path.leave(Exit::Throw);
                return Ok(Arg::unknown());
            }
            if self.visited(&recv, &call.name).0 == 0 {
                self.risk();
            }
        }
        let mut returned = None;
        // Sorting one item, or folding it without a start value, compares
        // nothing.
        let least = match call.name.as_str() {
            "sort" | "toSorted" => 2,
            _ if reduces && call.args.len() == 1 => 2,
            _ => 1,
        };
        let (fewest, most) = self.visited(&recv, &call.name);
        let callback = builtin::callback(&call.name).filter(|_| most >= least);
        if let Some((at, required)) = callback {
            let set = matches!(recv.val, Val::Object(Kind::Set(_)));
            let args = match call.name.as_str() {
                _ if reduces => vec![Arg::unknown(), item.clone()],
                // It compares two of them.
                "sort" | "toSorted" => vec![item.clone(), item.clone()],
                _ if set => vec![item.clone(), item.clone(), recv.clone()],
                _ => vec![item.clone(), key, recv.clone()],
            };
            let this = call.arg(at + 1).filter(|_| !reduces);
            let runs = fewest >= least;
            let each = (call.arg(at), this);
            returned = self.each_item(call, each, &args, required, runs, cx)?;
            if self.path.dead {
                return Ok(Arg::unknown());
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
            if let Some(step) = self.emit(
                &conditional,
                kind,
                evidence,
                "built-in writes its receiver",
                link,
            ) {
                step.scope = Some(recv.home);
                step.data.insert(
                    "target".into(),
                    json!(call
                        .text
                        .rsplit_once('.')
                        .map_or(call.text.as_str(), |x| x.0)),
                );
                if !recv.id.is_empty() {
                    step.data.insert("resource".into(), json!(recv.id));
                }
                if !recv.exact {
                    step.data.insert("alias".into(), json!(true));
                }
            }
            let shape = match &recv.val {
                Val::Object(Kind::Literal(shape)) => Some(shape),
                _ => recv.items(),
            };
            if let Some(shape) = shape {
                self.epoch += 1;
                if shape.is_locked() {
                    self.risk();
                }
                shape.publish();
            }
            let keeps = matches!(
                call.name.as_str(),
                "set" | "add" | "push" | "unshift" | "splice" | "fill"
            );
            let entry = match (map, &call.args[..]) {
                (true, [key, value]) => Some(self.pair(key.clone(), value.clone())),
                _ => None,
            };
            let held = match &entry {
                Some(entry) => std::slice::from_ref(entry),
                None => &call.args[..],
            };
            if let Some(items) = recv.items().filter(|_| keeps) {
                held.iter().for_each(|a| self.hold(items, a));
            }
            for a in call.args.iter().filter(|_| keeps) {
                if recv.home != Home::Local {
                    self.release(a, "stored_callback", cx, 0)?;
                }
            }
        }
        let mut fresh = call.fresh();
        if let Some(value) = &returned {
            fresh.extend(value.fresh.iter().cloned());
        }
        let mut out = match builtin::result(&call.name) {
            // There may be no such item.
            builtin::Shape::Item if map => item.join(Arg::new(Val::Undefined)),
            builtin::Shape::Item => self.element(&recv, Some(&Arg::unknown())),
            builtin::Shape::Array => {
                let at = call.link.at();
                let maps = matches!(call.name.as_str(), "map" | "flatMap");
                let known = self.every_item(&recv);
                let known = known.filter(|all| call.name == "map" || maps && all.is_empty());
                let items = match &known {
                    // It has one result for each item.
                    Some(all) if all.len() == fewest => self.shape(),
                    _ => self.items(),
                };
                match (&returned, call.name.as_str()) {
                    (Some(value), "map") if !items.is_open() => {
                        (0..fewest).for_each(|_| self.hold(&items, value));
                    }
                    (Some(value), "map" | "flatMap") => {
                        self.hold(&items, value);
                        self.hold_items(&items, value);
                    }
                    // The callback is not known, or there was nothing to call it for.
                    (None, "map" | "flatMap") if !items.is_open() && fewest == 0 => {}
                    (None, "map" | "flatMap") => {
                        items.publish();
                        self.hold(&items, &Arg::unknown());
                    }
                    (_, "split" | "matchAll" | "keys") => {}
                    // The array has them under their positions.
                    (_, "entries") if !map => match self.every_item(&recv) {
                        Some(all) => {
                            for (i, item) in all.into_iter().enumerate() {
                                let at = Arg::new(Val::Num(i as f64));
                                let entry = self.pair(at, item);
                                self.hold(&items, &entry);
                            }
                        }
                        None => {
                            items.publish();
                            let entry = self.pair(Arg::unknown(), item.clone());
                            self.hold(&items, &entry);
                        }
                    },
                    (_, "values") if map => {
                        match self.every_item(&recv) {
                            Some(all) => {
                                for entry in all {
                                    let value = match entry.items() {
                                        Some(_) => self.element_at(&entry, 1),
                                        None => Arg::unknown(),
                                    };
                                    self.hold(&items, &value);
                                }
                            }
                            None => {
                                items.publish();
                                self.hold(&items, &item);
                            }
                        };
                    }
                    _ => {
                        self.hold_items(&items, &recv);
                        // Arguments in front of the values that it adds.
                        let skip = match call.name.as_str() {
                            "concat" => 0,
                            "with" => 1,
                            "toSpliced" => 2,
                            _ => call.args.len(),
                        };
                        for a in call.args.iter().skip(skip) {
                            self.hold(&items, a);
                            self.hold_items(&items, a);
                        }
                    }
                }
                Arg::object(
                    Kind::Array(items),
                    format!("{at}:{}::{}", call.link.column, call.name),
                    Home::Local,
                )
            }
            builtin::Shape::Plain => {
                if matches!(
                    call.name.as_str(),
                    "sort" | "reverse" | "fill" | "set" | "add"
                ) {
                    recv
                } else if reduces {
                    // Without a round the start value is the result. Without
                    // a start value the first item takes its place.
                    let start = call.arg(1).cloned().unwrap_or(item);
                    match returned {
                        Some(value) => start.join(value),
                        None => start,
                    }
                } else {
                    call.plain()
                }
            }
        };
        out.fresh.extend(fresh);
        Ok(out)
    }

    /// Run the callback of a built-in for every item of a list, with the
    /// receiver that the call names for it. A list that may be empty does not
    /// have to run it, so a throw in the callback ends nothing here then.
    fn each_item(
        &mut self,
        call: &Call<'a>,
        (callback, this): (Option<&Arg<'a>>, Option<&Arg<'a>>),
        args: &[Arg<'a>],
        required: bool,
        runs: bool,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let Some(a) = callback else { return Ok(None) };
        let before = self.path.clone();
        let (first, mark) = (self.steps.len(), self.risks.len());
        let cx = cx.repeated(false);
        let returned = self.again(|e| match &a.val {
            Val::Func(c) => {
                // It takes the place of the object that has the method.
                let this = match this {
                    None => c.receiver(None),
                    given => c.with(given.cloned()),
                };
                let usage = Use::Value;
                e.callback_on(call, c, this, args, &cx, usage).map(Some)
            }
            // A text or a plain value takes the place of an optional one.
            _ if required || a.callable() => e.unknown_callback(call, a, &cx).map(|()| None),
            _ => Ok(None),
        })?;
        self.grouped(first, control::ROUND);
        let end = std::mem::replace(&mut self.path, before);
        if runs && end.fails() {
            match self.stuck(&end, first, mark) {
                true => self.path.dead = true,
                false => self.path.leave(Exit::Throw),
            }
        }
        Ok(returned)
    }

    /// A built-in runs a function that is not fully known.
    pub(super) fn unknown_callback(&mut self, call: &Call<'a>, a: &Arg<'a>, cx: &Cx) -> Result<()> {
        let inner = Call {
            unit: call.unit.clone(),
            recv: None,
            name: a.id.clone(),
            text: if a.id.is_empty() {
                "the callback".into()
            } else {
                a.id.clone()
            },
            raw: a.id.clone(),
            args: vec![Arg::new(Val::Rest)],
            link: call.link.clone(),
            new: false,
            usage: Use::Value,
            each: vec![],
            fetch: false,
        };
        match &a.val {
            Val::Any(all) => {
                self.alternatives(&inner, (all, &a.sources()), cx, false)?;
            }
            _ if a.home == Home::Global => {
                if self.global(&inner, &a.id, cx)?.is_none() {
                    self.unresolved(&inner, "callback of a built-in", cx)?;
                }
            }
            _ => {
                self.unresolved(&inner, "parameter callback", cx)?;
            }
        }
        Ok(())
    }

    pub(super) fn global(
        &mut self,
        call: &Call<'a>,
        path: &str,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let path = ["globalThis.", "window.", "self.", "global."]
            .iter()
            .find_map(|p| path.strip_prefix(p))
            .unwrap_or(path);
        if path == "require" {
            if let Some(Val::Str(spec)) = call.arg(0).map(|a| a.val.clone()) {
                let importer = call.unit.path.clone();
                return Ok(match self.module_export(&importer, &spec, "*", 0)? {
                    Some(found) => Some(self.found(found)?),
                    None => None,
                });
            }
        }
        if let Some(many) = builtin::scheduler(path) {
            self.effect(call, cx, "timer", "inferred", "schedules a callback");
            if let Some(first) = call.arg(0) {
                // The callback gets the arguments behind the delay.
                let skip = match path {
                    "setTimeout" | "setInterval" => 2,
                    "setImmediate" | "process.nextTick" => 1,
                    _ => call.args.len(),
                };
                let given = call.args.get(skip..).unwrap_or_default();
                match &first.val {
                    Val::Func(_) | Val::Any(_) => {
                        self.release_as(&first.given(given), "deferred", many, cx, 0)?;
                    }
                    _ if first.callable() => {
                        for a in given {
                            self.release(a, "callback", cx, 0)?;
                        }
                    }
                    _ => {}
                }
                if first.home == Home::Argument && !matches!(first.val, Val::Func(_)) {
                    let later = cx.deferred("deferred", many);
                    self.effect(call, &later, "dispatch", "unknown", "parameter callback");
                }
            }
            return Ok(Some(call.plain()));
        }
        if path == "Array" {
            let items = self.listed_arguments(call);
            let id = format!("{}:{}::array", call.link.at(), call.link.column);
            let mut out = Arg::object(Kind::Array(items), id, Home::Local);
            out.fresh = call.fresh();
            return Ok(Some(out));
        }
        if call.new {
            if path == "Request" {
                return Ok(Some(self.request_of(call, cx)?));
            }
            if path == "Headers" {
                let id = format!("{}:{}::headers", call.link.at(), call.link.column);
                return Ok(Some(self.headers_of(call.arg(0), id)));
            }
            let kind = match path {
                "Map" | "WeakMap" => Some((Kind::Map(self.filled(call)), "map")),
                "Set" | "WeakSet" => Some((Kind::Set(self.filled(call)), "set")),
                "Promise" => return self.promise_by(call, cx).map(Some),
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
        // Without new it ignores its arguments.
        let count = match path == "Date" && !call.new {
            true => 0,
            false => call.args.len(),
        };
        let kind = match builtin::global(path, count) {
            Some(kind) => kind.to_owned(),
            None => match own {
                Some(kind) => kind,
                None => return Ok(None),
            },
        };
        match kind.as_str() {
            "" => {
                let mut out = call.plain();
                if builtin::buffer(path) {
                    // Later calls can fill it.
                    out.id = format!("{}:{}::buffer", call.link.at(), call.link.column);
                }
                let first = self.steps.len();
                match (path, call.arg(0)) {
                    ("JSON.stringify", Some(value)) => {
                        // A replacer can leave out any part.
                        let replacer = call.arg(1).filter(|a| a.nullish() != Some(true));
                        let cx = match replacer {
                            Some(_) => &cx.guarded("the replacer keeps this part"),
                            None => cx,
                        };
                        let written = self.serialize(call, value, (true, ""), cx, &mut vec![])?;
                        out.fresh.extend(written);
                    }
                    ("structuredClone", Some(value)) => {
                        let copied = self.serialize(call, value, (false, ""), cx, &mut vec![])?;
                        out.fresh.extend(copied);
                    }
                    _ => {}
                }
                if throwing(path, &call.args) {
                    self.risk();
                }
                match path {
                    "Object.keys" | "Object.values" | "Object.entries" | "Array.from"
                    | "Array.of" => {
                        let label = format!("{}:{}::{path}", call.link.at(), call.link.column);
                        let items = self.shape();
                        let first = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
                        match (path, &first.val) {
                            ("Array.of", _) => {
                                if call.args.iter().any(|a| matches!(a.val, Val::Rest)) {
                                    items.publish();
                                }
                                call.args.iter().for_each(|a| self.hold(&items, a));
                            }
                            ("Array.from", _) => {
                                let from = match &first.val {
                                    Val::Object(Kind::Literal(shape)) => {
                                        self.array_like(&first, shape)
                                    }
                                    _ => first.clone(),
                                };
                                match call.arg(1).is_some_and(Arg::callable) {
                                    true => self.mapped(call, &from, &items, cx)?,
                                    false => self.hold_items(&items, &from),
                                }
                            }
                            (_, Val::Object(Kind::Literal(shape))) => {
                                let doubted = |name: &Rc<str>| shape.is_doubted(name);
                                let doubted = shape.names().iter().any(doubted);
                                if shape.is_open() || !first.exact || doubted {
                                    items.publish();
                                }
                                let all = match path {
                                    "Object.keys" => {
                                        let names = shape.names().into_iter();
                                        names.map(|name| (name, Arg::unknown())).collect()
                                    }
                                    _ => self.enumerate(call, &first, shape, cx)?,
                                };
                                for (name, value) in all {
                                    let value = match path {
                                        "Object.keys" => Arg::new(Val::Str(name)),
                                        "Object.entries" => {
                                            self.pair(Arg::new(Val::Str(name)), value)
                                        }
                                        _ => value,
                                    };
                                    self.hold(&items, &value);
                                }
                            }
                            ("Object.keys" | "Object.entries", _) => items.publish(),
                            _ => self.hold_items(&items, &first),
                        }
                        out = Arg {
                            fresh: out.fresh,
                            ..Arg::object(Kind::Array(items), label, Home::Local)
                        };
                    }
                    "JSON.stringify" | "JSON.parse" => {
                        // A list of keys can take the place of the replacer.
                        let parses = path == "JSON.parse";
                        let args = [Arg::unknown(), Arg::unknown()];
                        let value =
                            self.each_item(call, (call.arg(1), None), &args, false, false, cx)?;
                        // It runs in turn with the getters.
                        self.grouped(first, control::ROUND);
                        out.fresh.extend(value.into_iter().flat_map(|v| v.fresh));
                        if parses {
                            out.val = Val::Unknown;
                        }
                    }
                    "Object.freeze" | "Object.seal" => {
                        if let Some(a) = call.arg(0) {
                            if let Some(shape) = a.shared() {
                                let lock = match path {
                                    _ if !(a.exact && self.certain(shape, cx)) => Lock::Maybe,
                                    "Object.seal" => Lock::Sealed,
                                    _ => Lock::Frozen,
                                };
                                shape.lock(lock);
                            }
                            out = a.clone();
                        }
                    }
                    // With new they are objects.
                    "String" | "Number" | "Boolean" if !call.new => {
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
                    "Promise.resolve" => {
                        let none = || Arg::new(Val::Undefined);
                        out = call.arg(0).cloned().unwrap_or_else(none);
                        // A promise is its own result.
                        out = self.adopted(call, out, cx)?;
                        if !matches!(out.val, Val::Object(Kind::Promise(..))) {
                            let fate = out.fate();
                            out = promise_of(out, fate);
                        }
                    }
                    "Promise.reject" => {
                        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
                        let inner = Cx {
                            caught: cx.caught && awaited,
                            ..cx.clone()
                        };
                        self.effect(call, &inner, "error", "proven", promise::REJECTED);
                        out = promise_of(Arg::unknown(), Fate::Rejects);
                        if let (false, Some(step)) = (awaited, self.steps[first..].last_mut()) {
                            out.id = call.promise();
                            step.promises.insert(out.id.clone(), Carry::Open);
                            self.rejected.insert(out.id.clone());
                        }
                    }
                    "Promise.try" => out = self.attempted(call, cx)?,
                    "Promise.all" | "Promise.allSettled" | "Promise.any" | "Promise.race" => {
                        let inner = Arg {
                            fresh: call.fresh(),
                            ..Arg::unknown()
                        };
                        let id = call.promise();
                        let (fate, value) = self.settled_list(call, path, &id, cx)?;
                        let mut value = value.unwrap_or(inner);
                        value.fresh.extend(call.fresh());
                        out = Arg {
                            id,
                            ..promise_of(value, fate)
                        };
                    }
                    "Object.groupBy" | "Map.groupBy" => {
                        let first = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
                        let args = [self.element(&first, None), Arg::unknown()];
                        let (fewest, most) = self.visited(&first, "find");
                        if most > 0 {
                            let each = (call.arg(1), None);
                            let runs = fewest > 0;
                            let group = self.each_item(call, each, &args, true, runs, cx)?;
                            // The names of the groups come from it.
                            out.fresh.extend(group.iter().flat_map(Arg::sources));
                        }
                        out.val = Val::Unknown;
                    }
                    "Reflect.apply" | "Reflect.construct" => {
                        return self.reflect(call, cx).map(Some)
                    }
                    _ if builtin::hands_back(path) => {
                        // It can run or return anything that it was given.
                        self.escape(call, cx)?;
                        out.val = Val::Unknown;
                    }
                    "structuredClone" => out.val = Val::Unknown,
                    _ => {}
                }
                Ok(Some(out))
            }
            "assign" => {
                let none = || Arg::new(Val::Undefined);
                let target = call.arg(0).cloned().unwrap_or_else(none);
                if target.nullish() == Some(true) {
                    // It fails before it reads any source.
                    let link = call.link.clone();
                    let reason = "writes to an absent value";
                    self.emit(cx, "error", "inferred", reason, link);
                    self.path.leave(Exit::Throw);
                    return Ok(Some(Arg::unknown()));
                }
                if target.doubtful() {
                    self.risk();
                }
                if path == "Object.assign" {
                    for source in call.args.iter().skip(1) {
                        self.copy(call, &target, source, cx)?;
                    }
                    if self.path.dead {
                        return Ok(Some(target));
                    }
                } else {
                    if let Some(shape) = target.state() {
                        self.epoch += 1;
                        shape.blur();
                        let sources = call.args.iter().skip(1).flat_map(Arg::sources);
                        shape.mix(sources.collect::<Vec<_>>());
                    }
                    // A new accessor runs with any later use of the object.
                    for a in call.args.iter().skip(1) {
                        self.release(a, "callback", cx, 0)?;
                    }
                }
                let link = call.link.clone();
                if let Some(step) = self.emit(
                    cx,
                    "mutation.assign",
                    "proven",
                    "writes its first argument",
                    link,
                ) {
                    step.scope = Some(target.home);
                    step.data.insert("target".into(), json!(target.id));
                    if !target.id.is_empty() {
                        step.data.insert("resource".into(), json!(target.id));
                    }
                }
                Ok(Some(target))
            }
            "network" => {
                // Whatever name the call uses, the platform reads its options.
                let call = &match path {
                    "fetch" => self.options(call, cx)?,
                    _ => call.clone(),
                };
                if self.path.dead {
                    return Ok(Some(Arg::unknown()));
                }
                self.effect(call, cx, "network", "inferred", "call spelling model");
                self.escape(call, cx)?;
                if path == "navigator.sendBeacon" {
                    // It only tells whether the browser has taken the data.
                    return Ok(Some(call.plain()));
                }
                let mut reply = call.opaque();
                reply.val = Val::Object(Kind::Builtin);
                Ok(Some(promise_of(reply, Fate::Open)))
            }
            "environment" => {
                let id = format!("{path}()");
                let source = Source::Environment;
                let (name, home, site) = (id.clone(), Home::Global, call.link.clone());
                let mut out = Arg::object(Kind::Builtin, id.clone(), home);
                out.fresh = call.fresh();
                self.read(
                    cx,
                    Input {
                        id,
                        name,
                        home,
                        site,
                        source,
                    },
                );
                Ok(Some(out))
            }
            "log" | "timer" | "process" => {
                let ends = matches!(path, "process.exit" | "process.abort");
                let reason = if ends { summary::ENDS } else { "built-in" };
                self.effect(call, cx, &kind, "inferred", reason);
                // Nothing after it runs, not even a handler.
                self.path.dead |= ends;
                Ok(Some(call.plain()))
            }
            kind => self
                .effectful(call, kind, "call spelling model", cx)
                .map(Some),
        }
    }

    /// The items of an object with a length, as `Array.from` reads them.
    fn array_like(&mut self, object: &Arg<'a>, shape: &Rc<Shape<'a>>) -> Arg<'a> {
        /// Longer lists only keep the items that they name.
        const MOST: f64 = 32.0;
        let items = self.shape();
        let fixed = |name: &str| !(shape.is_doubted(name) || shape.has_accessor(name));
        let length = shape.prop("length").filter(|_| fixed("length"));
        let length = match length.map(|l| l.val) {
            Some(Val::Num(n)) => Some(n.trunc().max(0.0)),
            None if !shape.is_open() && fixed("length") => Some(0.0),
            _ => None,
        };
        let known = object.exact && !shape.is_open();
        match length.filter(|n| known && *n <= MOST) {
            Some(length) => {
                for i in 0..length as usize {
                    let name = i.to_string();
                    let item = match shape.prop(&name) {
                        None if fixed(&name) => Arg::new(Val::Undefined),
                        Some(item) if fixed(&name) => item,
                        _ => Arg::unknown(),
                    };
                    self.hold(&items, &item);
                }
            }
            None => {
                items.publish();
                let numbered = |name: &str| name.parse::<u32>().is_ok();
                let all = shape.entries().into_iter();
                for (_, item) in all.filter(|(name, _)| numbered(name)) {
                    self.hold(&items, &item);
                }
                self.hold(&items, &Arg::unknown());
            }
        }
        let out = Arg::object(Kind::Array(items), String::new(), Home::Local);
        Arg {
            fresh: object.sources(),
            ..out
        }
    }

    /// The results of `Array.from` with a function for every item.
    fn mapped(
        &mut self,
        call: &Call<'a>,
        from: &Arg<'a>,
        items: &Rc<Shape<'a>>,
        cx: &Cx,
    ) -> Result<()> {
        let all = self.every_item(from);
        let count = all.as_ref().map(Vec::len);
        if count == Some(0) {
            return Ok(());
        }
        let args = [self.element(from, None), Arg::unknown()];
        let each = (call.arg(1), call.arg(2));
        let value = self.each_item(call, each, &args, false, count.is_some(), cx)?;
        match (value, count) {
            (Some(value), Some(count)) => {
                (0..count).for_each(|_| self.hold(items, &value));
            }
            (value, _) => {
                items.publish();
                self.hold(items, &value.unwrap_or_else(Arg::unknown));
            }
        }
        Ok(())
    }

    /// `Reflect.apply` and `Reflect.construct` call their first argument.
    fn reflect(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let new = call.name == "construct";
        let none = || Arg::new(Val::Undefined);
        let target = call.arg(0).cloned().unwrap_or_else(none);
        let mut args = vec![];
        if let Some(list) = call.arg(if new { 1 } else { 2 }).cloned() {
            self.unpack(&list, cx, &mut args)?;
        }
        let this = call.arg(1).cloned().unwrap_or_else(none);
        let known = |c: &Rc<Closure<'a>>| {
            let mut next = Closure::new(c.def.clone(), c.scope.clone(), c.with(Some(this.clone())));
            (next.bind, next.bound) = (Bind::Fixed, c.bound.clone());
            Rc::new(next)
        };
        let val = match &target.val {
            Val::Func(c) if !new => Val::Func(known(c)),
            Val::Any(all) if !new => Val::Any(Rc::new(Choice {
                functions: all.functions.iter().map(known).collect(),
                ..(**all).clone()
            })),
            other => other.clone(),
        };
        let inner = Call {
            recv: None,
            name: String::new(),
            args,
            new,
            ..call.clone()
        };
        self.dispatch(&inner, Arg { val, ..target }, cx, false)
    }

    /// Items of a new array. A single number is its length.
    fn listed_arguments(&mut self, call: &Call<'a>) -> Rc<Shape<'a>> {
        let items = self.shape();
        let known = match &call.args[..] {
            [Arg {
                val: Val::Num(length),
                ..
            }] => *length == 0.0,
            // Any other object or plain value is the only item.
            [one] => !matches!(
                one.val,
                Val::Unknown | Val::Rest | Val::Object(Kind::Unknown | Kind::Builtin)
            ),
            all => !all.iter().any(|a| matches!(a.val, Val::Rest)),
        };
        if !known {
            items.publish();
        }
        for a in &call.args {
            let length = call.args.len() == 1 && matches!(a.val, Val::Num(_));
            if !(length || matches!(a.val, Val::Rest)) {
                self.hold(&items, a);
            }
        }
        items
    }

    /// Items of a container that a constructor fills from another one.
    fn filled(&mut self, call: &Call<'a>) -> Rc<Shape<'a>> {
        let items = self.shape();
        if let Some(from) = call.arg(0) {
            self.hold_items(&items, from);
        }
        items
    }

    pub(super) fn external(
        &mut self,
        call: &Call<'a>,
        module: &str,
        path: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let sql = match call.arg(0).map(|a| &a.val) {
            Some(Val::Str(s)) => Some(&**s),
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
        if path.contains("()")
            || path.matches('.').count() > 1
            || call.recv.is_some() && path.contains('.')
        {
            return self
                .unresolved(call, "method of an external object", cx)
                .map(|_| result(call));
        }
        let key = (call.unit.path.clone(), module.to_owned(), path.to_owned());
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
                // Syntax alone does not tell how often it runs.
                &Cx {
                    sure: false,
                    once: false,
                    many: true,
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
}

impl Method {
    pub(super) fn from(name: &str) -> Self {
        // Dates and typed arrays have setters. Everything else only reads.
        if name.starts_with("set") {
            Self::Collection
        } else {
            Self::Read
        }
    }
}
