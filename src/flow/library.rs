//! What platform objects and installed packages do.
use super::{
    builtin::Method,
    calls::Call,
    members::{of_class, Member},
    promise::promise_of,
    walk::Use,
    *,
};

/// Objects inside of objects that a copy or a text includes.
const MAX_SERIALIZED: usize = 32;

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
        let item = self.element(&recv, None);
        let reduces = matches!(call.name.as_str(), "reduce" | "reduceRight");
        if reduces && call.args.len() == 1 && !matches!(call.args[0].val, Val::Rest) {
            // Without a start value an empty list is an error.
            if self.vacant(&recv) {
                let link = call.link.clone();
                let reason = "reduce of an empty list without a start value";
                self.emit(cx, "error", "inferred", reason, link);
                self.path.leave(Exit::Throw);
                return Ok(Arg::unknown());
            }
            if self.every_item(&recv).is_none() {
                self.risk();
            }
        }
        let mut returned = None;
        // The callback of an empty list never runs.
        let callback = builtin::callback(&call.name).filter(|_| !self.vacant(&recv));
        if let Some((at, required)) = callback {
            let args = match reduces {
                true => vec![Arg::unknown(), item.clone()],
                false => vec![item.clone(), Arg::unknown(), recv.clone()],
            };
            let this = call.arg(at + 1).filter(|_| !reduces);
            returned = self.each_item(call, call.arg(at), this, &args, required, cx)?;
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
                shape.publish();
            }
            let keeps = matches!(
                call.name.as_str(),
                "set" | "add" | "push" | "unshift" | "splice" | "fill"
            );
            for a in call.args.iter().filter(|_| keeps) {
                if let Some(items) = recv.items() {
                    self.hold(items, a);
                }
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
            builtin::Shape::Item => self.element(&recv, Some(&Arg::unknown())),
            builtin::Shape::Array => {
                let at = call.link.at();
                let items = self.items();
                match (&returned, call.name.as_str()) {
                    (Some(value), "map" | "flatMap") => {
                        self.hold(&items, value);
                        self.hold_items(&items, value);
                    }
                    (_, "split" | "matchAll" | "keys") => {}
                    _ => {
                        self.hold_items(&items, &recv);
                        for a in call.args.iter().filter(|_| call.name != "filter") {
                            // Values that concat, with and toSpliced add.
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

    /// Run the callback of a built-in for every item of a list. The list may be
    /// empty, so a throw in the callback ends nothing here.
    fn each_item(
        &mut self,
        call: &Call<'a>,
        callback: Option<&Arg<'a>>,
        this: Option<&Arg<'a>>,
        args: &[Arg<'a>],
        required: bool,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let Some(a) = callback else { return Ok(None) };
        let before = self.path.clone();
        let first = self.steps.len();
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
        self.path = before;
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
        };
        match &a.val {
            Val::Any(all) => {
                self.alternatives(&inner, &all.clone(), cx, false)?;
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
            if path == "Request" {
                return Ok(Some(self.request_of(call, cx)?));
            }
            let kind = match path {
                "Map" | "WeakMap" => Some((Kind::Map(self.filled(call)), "map")),
                "Set" | "WeakSet" => Some((Kind::Set(self.filled(call)), "set")),
                "Array" => Some((Kind::Array(self.filled(call)), "array")),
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
                let first = self.steps.len();
                match (path, call.arg(0)) {
                    ("Object.values" | "Object.entries", Some(value)) => {
                        self.enumerate(call, value, cx)?
                    }
                    ("JSON.stringify", Some(value)) => {
                        // A replacer can leave out any part.
                        let replacer = call.arg(1).filter(|a| a.nullish() != Some(true));
                        let cx = match replacer {
                            Some(_) => &cx.guarded("the replacer keeps this part"),
                            None => cx,
                        };
                        let written = self.serialize(call, value, true, cx, &mut vec![])?;
                        out.fresh.extend(written);
                    }
                    ("structuredClone", Some(value)) => {
                        let copied = self.serialize(call, value, false, cx, &mut vec![])?;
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
                        let items = self.items();
                        let first = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
                        match (path, &first.val) {
                            ("Object.keys", _) => {}
                            ("Array.of", _) => {
                                call.args.iter().for_each(|a| self.hold(&items, a));
                            }
                            (_, Val::Object(Kind::Literal(shape))) => {
                                for (_, value) in shape.entries() {
                                    self.hold(&items, &value);
                                }
                            }
                            _ => self.hold_items(&items, &first),
                        }
                        if path == "Array.from" {
                            let args = [self.element(&first, None), Arg::unknown()];
                            let each = (call.arg(1), call.arg(2));
                            if let Some(value) =
                                self.each_item(call, each.0, each.1, &args, false, cx)?
                            {
                                self.hold(&items, &value);
                            }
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
                        let value = self.each_item(call, call.arg(1), None, &args, false, cx)?;
                        // It runs in turn with the getters.
                        self.grouped(first, control::ROUND);
                        out.fresh.extend(value.into_iter().flat_map(|v| v.fresh));
                        if parses {
                            out.val = Val::Unknown;
                        }
                    }
                    "Object.freeze" | "Object.seal" => {
                        if let Some(a) = call.arg(0) {
                            a.shared().iter().for_each(|shape| shape.freeze());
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
                    "Promise.resolve" => {
                        out = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
                        let fate = out.fate();
                        out = promise_of(out, fate);
                    }
                    "Promise.reject" => {
                        let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
                        let inner = Cx {
                            caught: cx.caught && awaited,
                            ..cx.clone()
                        };
                        self.effect(call, &inner, "error", "proven", "rejected promise");
                        out = promise_of(Arg::unknown(), Fate::Rejects);
                        if let (false, Some(step)) = (awaited, self.steps[first..].last_mut()) {
                            out.id = call.promise();
                            step.promise.clone_from(&out.id);
                        }
                    }
                    _ if path.starts_with("Promise.") => {
                        let inner = Arg {
                            fresh: call.fresh(),
                            ..Arg::unknown()
                        };
                        let id = call.promise();
                        let fate = self.settled_list(call, path, &id);
                        out = Arg {
                            id,
                            ..promise_of(inner, fate)
                        };
                    }
                    "structuredClone" => {
                        out.val = Val::Unknown;
                    }
                    _ => {}
                }
                Ok(Some(out))
            }
            "assign" => {
                let target = call.arg(0).cloned().unwrap_or_else(Arg::unknown);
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
                let call = &match path {
                    "fetch" => self.options(call, cx)?,
                    _ => call.clone(),
                };
                if self.path.dead {
                    return Ok(Some(Arg::unknown()));
                }
                self.effect(call, cx, "network", "inferred", "call spelling model");
                self.escape(call, cx)?;
                let mut reply = call.opaque();
                reply.val = Val::Object(Kind::Builtin);
                Ok(Some(promise_of(reply, Fate::Open)))
            }
            "log" | "timer" | "process" => {
                self.effect(call, cx, &kind, "inferred", "built-in");
                Ok(Some(call.plain()))
            }
            kind => self
                .effectful(call, kind, "call spelling model", cx)
                .map(Some),
        }
    }

    /// Items of a container that a constructor fills from another one.
    fn filled(&mut self, call: &Call<'a>) -> Rc<Shape<'a>> {
        let items = self.shape();
        if let Some(from) = call.arg(0) {
            self.hold_items(&items, from);
        }
        items
    }

    /// Reading every property of an object runs its getters.
    pub(super) fn enumerate(&mut self, call: &Call<'a>, value: &Arg<'a>, cx: &Cx) -> Result<()> {
        let Val::Object(Kind::Literal(shape)) = &value.val else {
            return Ok(());
        };
        let each = shape.names().into_iter().flat_map(|name| {
            let known = value.exact && !shape.is_loose(&name);
            let all = shape.getters(&name).into_iter();
            all.map(move |c| (c, known))
        });
        for (c, known) in each.collect::<Vec<_>>() {
            let link = call.link.clone();
            if known {
                self.accessor(&c, value, &[], link, cx)?;
            } else {
                let inner = cx.guarded("the object has this accessor");
                self.aside(&value.sources(), |e| {
                    e.accessor(&c, value, &[], link, &inner)
                })?;
            }
        }
        Ok(())
    }

    /// Copy or print a value with everything in it. Its getters run, and an
    /// object can supply something else for a text. Returns what the values
    /// from its own code depend on.
    fn serialize(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        text: bool,
        cx: &Cx,
        around: &mut Vec<*const Shape<'a>>,
    ) -> Result<BTreeSet<String>> {
        let mut fresh = BTreeSet::new();
        if self.path.dead {
            return Ok(fresh);
        }
        self.work += 1;
        if around.len() > MAX_SERIALIZED || self.work > MAX_WORK {
            self.limited = true;
            return Ok(fresh);
        }
        let sources = value.sources();
        let certain = value.exact || !matches!(value.val, Val::Object(_));
        let inner = match certain {
            true => cx.clone(),
            false => cx.guarded("this object is the value"),
        };
        let own = match &value.val {
            Val::Object(Kind::Literal(_) | Kind::Instance(..)) if text => {
                self.member(value, "toJSON").val
            }
            _ => Val::Undefined,
        };
        if let Val::Func(c) = &own {
            let this = Some(value.clone());
            let mut given = Arg::unknown();
            let before = self.path.clone();
            let end = self.arm(&before, &sources, |e| {
                given = e.callback_on(call, c, this, &[], &inner, Use::Value)?;
                Ok(())
            })?;
            if certain && end.fails() {
                self.path.leave(Exit::Throw);
                return Ok(fresh);
            }
            fresh.extend(given.sources());
            // The result has no second chance to replace itself.
            fresh.extend(self.serialize_parts(call, &given, text, &inner, around)?);
            if certain {
                return Ok(fresh);
            }
        } else if matches!(own, Val::Any(_)) {
            self.unknown_callback(call, &Arg::new(own), &inner)?;
        }
        fresh.extend(self.serialize_parts(call, value, text, &inner, around)?);
        Ok(fresh)
    }

    fn serialize_parts(
        &mut self,
        call: &Call<'a>,
        value: &Arg<'a>,
        text: bool,
        cx: &Cx,
        around: &mut Vec<*const Shape<'a>>,
    ) -> Result<BTreeSet<String>> {
        let mut fresh = BTreeSet::new();
        let shape = match &value.val {
            Val::Object(Kind::Literal(shape) | Kind::Array(shape)) => shape.clone(),
            Val::Object(Kind::Map(shape) | Kind::Set(shape)) if !text => shape.clone(),
            _ => return Ok(fresh),
        };
        if around.contains(&Rc::as_ptr(&shape)) {
            // A text cannot contain itself.
            if text {
                self.risk();
            }
            return Ok(fresh);
        }
        around.push(Rc::as_ptr(&shape));
        let cx = match value.items().is_some() && self.every_item(value).is_none() {
            true => &cx.repeated(false),
            false => cx,
        };
        for name in shape.names() {
            let getters = shape.getters(&name);
            let known = value.exact && !shape.is_loose(&name) && getters.len() == 1;
            for c in &getters {
                let link = call.link.clone();
                let given = if known {
                    self.accessor(c, value, &[], link, cx)?
                } else {
                    let inner = cx.guarded("the object has this accessor");
                    self.aside(&value.sources(), |e| {
                        e.accessor(c, value, &[], link, &inner)
                    })?
                };
                fresh.extend(given.sources());
                fresh.extend(self.serialize(call, &given, text, cx, around)?);
            }
            if let Some(part) = shape
                .prop(&name)
                .filter(|p| p.shared().is_some() || of_class(p))
            {
                fresh.extend(self.serialize(call, &part, text, cx, around)?);
            }
        }
        around.pop();
        Ok(fresh)
    }

    /// `Object.assign`: every property of the source is read and then written.
    fn copy(&mut self, call: &Call<'a>, target: &Arg<'a>, source: &Arg<'a>, cx: &Cx) -> Result<()> {
        if source.nullish() == Some(true) || matches!(source.val, Val::Bool(_) | Val::Num(_)) {
            return Ok(());
        }
        let from = match &source.val {
            Val::Object(Kind::Literal(from)) => Some(from.clone()),
            _ => None,
        };
        if from.as_ref().is_none_or(|from| from.is_open()) {
            // It can have any property, and every setter can run.
            self.receive_any(call, target, source, cx)?;
        }
        let Some(from) = from else { return Ok(()) };
        for name in from.names() {
            if self.path.dead {
                return Ok(());
            }
            let value = from.prop(&name);
            let getters = from.getters(&name);
            let one = |e: &mut Self, cx: &Cx| {
                let value = match (value, &getters[..]) {
                    (None, [c]) => e.accessor(c, source, &[], call.link.clone(), cx)?,
                    // A property with a setter only reads as undefined.
                    (None, []) => Arg::new(Val::Undefined),
                    (value, all) => {
                        let mut value = value.unwrap_or_else(Arg::unknown);
                        for c in all {
                            let link = call.link.clone();
                            value = value.join(e.accessor(c, source, &[], link, cx)?);
                        }
                        value
                    }
                };
                e.receive(call, target, &name, value.clone(), cx)?;
                Ok(value)
            };
            if source.exact && !(from.is_loose(&name) || from.is_doubted(&name)) {
                one(self, cx)?;
            } else {
                let inner = cx.guarded("the source has this property");
                self.aside(&source.sources(), |e| one(e, &inner))?;
            }
        }
        Ok(())
    }

    /// Write one copied property.
    fn receive(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        name: &Rc<str>,
        value: Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if self.path.dead {
            return Ok(());
        }
        if let Some(parts) = target.either() {
            for part in parts.iter() {
                let inner = cx.guarded("this object is the target");
                self.receive(call, part, name, value.clone(), &inner)?;
            }
            return Ok(());
        }
        let link = call.link.clone();
        let class = match &target.val {
            Val::Object(Kind::Instance(class, ..)) => Some(class.clone()),
            _ => None,
        };
        if let Some(class) = class {
            if let Some(Member::Method(def, _)) = self.class_member(&class, name, true) {
                let this = Some(target.clone());
                self.enter_call(&def, None, this, &[value], link, cx, Use::Discarded)?;
                return Ok(());
            }
        }
        if let Val::Object(Kind::Literal(shape)) = &target.val {
            if shape.is_frozen() {
                self.risk();
            }
            let setters = shape.setters(name);
            if let ([c], true) = (&setters[..], target.exact && !shape.is_loose(name)) {
                self.accessor(c, target, &[value], link, cx)?;
                return Ok(());
            }
            for c in &setters {
                let inner = cx.guarded("the object has this accessor");
                let args = std::slice::from_ref(&value);
                self.aside(&target.sources(), |e| {
                    e.accessor(c, target, args, link.clone(), &inner)
                })?;
            }
            self.epoch += 1;
            let mut value = value.clone();
            if target.home != Home::Local {
                self.settle_in(&mut value, target, name);
            }
            shape.write(name.clone(), value, self.certain(shape, cx));
        } else if let Some(items) = target.items() {
            self.epoch += 1;
            items.publish();
            self.hold(items, &value);
        }
        self.replace_member(target, name, &value);
        self.write_field(target, Some(name), &value, cx);
        if target.home != Home::Local {
            self.release(&value, "stored_callback", cx, 0)?;
        }
        Ok(())
    }

    /// Some properties of the source are not known.
    fn receive_any(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        source: &Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        if let Val::Object(Kind::Literal(shape)) = &target.val {
            let inner = cx.guarded("the source has this property");
            for c in shape.any_setter() {
                self.aside(&source.sources(), |e| {
                    let link = call.link.clone();
                    e.accessor(&c, target, &[Arg::unknown()], link, &inner)
                })?;
            }
        }
        if let Some(state) = target.state() {
            self.epoch += 1;
            state.blur();
            state.mix(source.sources());
        }
        Ok(())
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
