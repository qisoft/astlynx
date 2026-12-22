//! What platform objects and installed packages do.
use super::{builtin::Method, calls::Call, enter::promise_of, walk::Use, *};

impl<'a> Engine<'a, '_, '_> {
    pub(super) fn builtin(
        &mut self,
        call: &Call<'a>,
        method: Method,
        kind: &str,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let recv = call.recv.clone().unwrap_or_else(Arg::unknown);
        let item = recv.part("[]");
        let mut returned = None;
        let before = self.path.clone();
        if let Some((at, required)) = builtin::callback(&call.name) {
            let args = if call.name.starts_with("reduce") {
                vec![Arg::unknown(), item.clone()]
            } else {
                vec![item.clone(), Arg::unknown(), recv.clone()]
            };
            if let Some(a) = call.arg(at) {
                match &a.val {
                    Val::Func(c) => {
                        returned =
                            Some(self.rounds(|e| {
                                e.callback(call, c, &args, &cx.repeated(false), None)
                            })?);
                    }
                    // A text or a plain value takes the place of an optional one.
                    _ if required || a.callable() => {
                        self.rounds(|e| e.unknown_callback(call, a, &cx.repeated(false)))?
                    }
                    _ => {}
                }
            }
        }
        // The list may be empty, so a throw in the callback ends nothing here.
        self.path = before;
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
            if let Val::Object(Kind::Literal(shape)) = &recv.val {
                self.epoch += 1;
                shape.publish();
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
                if matches!(
                    call.name.as_str(),
                    "sort" | "reverse" | "fill" | "set" | "add"
                ) {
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

    /// Run code once for every item of a list.
    fn rounds<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let first = self.steps.len();
        self.later += 1;
        let result = run(self);
        self.later -= 1;
        self.grouped(first, control::ROUND);
        result
    }

    /// A built-in runs a function that is not fully known.
    fn unknown_callback(&mut self, call: &Call<'a>, a: &Arg<'a>, cx: &Cx) -> Result<()> {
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

    pub(super) fn promise(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let settled = match call.recv.as_ref().map(|r| &r.val) {
            Some(Val::Object(Kind::Promise(inner))) => (**inner).clone(),
            _ => Arg::unknown(),
        };
        let settled = flat(settled);
        // What the next one fulfills with, by the outcome of this one.
        let mut fulfilled = settled.clone();
        let mut handled = None;
        // Callbacks that always throw.
        let mut failing = 0;
        // One promise either fulfills or rejects.
        let activation = self.activation();
        for (i, a) in call.args.iter().enumerate() {
            let rejected = call.name == "catch" || i == 1;
            let always = call.name == "finally";
            let mut inner = if always {
                cx.clone()
            } else {
                let text = if rejected {
                    "the promise rejects"
                } else {
                    "the promise fulfills"
                };
                cx.under(Guard {
                    text: text.into(),
                    at: Some((activation, 0)),
                    branch: usize::from(rejected),
                    of: 2,
                })
            };
            let awaited = matches!(call.usage, Use::Awaited | Use::Joined);
            if awaited && call.name == "then" && call.args.len() == 1 {
                // The await throws if the promise rejects.
                inner = cx.clone();
            }
            if !awaited {
                // The code around has moved on when the callback fails.
                inner.caught = false;
                inner.sure = false;
                inner.once = false;
            }
            let first = self.steps.len();
            match &a.val {
                Val::Func(c) => {
                    let input = if rejected || always {
                        Arg::unknown()
                    } else {
                        settled.clone()
                    };
                    let before = self.path.clone();
                    let mut value = Arg::unknown();
                    let end = self.arm(&before, &BTreeSet::new(), |e| {
                        value = e.callback(call, c, &[input], &inner, Some("promise"))?;
                        Ok(())
                    })?;
                    failing += usize::from(end.fails());
                    match (always, rejected) {
                        (true, _) => {}
                        (_, true) => handled = Some(flat(value)),
                        (_, false) => fulfilled = flat(value),
                    }
                }
                _ if a.callable() => {
                    inner.timing = inner.timing.or(Some("promise"));
                    self.aside(&BTreeSet::new(), |e| {
                        e.unknown_callback(call, a, &inner)?;
                        Ok(Arg::unknown())
                    })?;
                    match (always, rejected) {
                        (true, _) => {}
                        (_, true) => handled = Some(Arg::unknown()),
                        (_, false) => fulfilled = Arg::unknown(),
                    }
                }
                _ => {}
            }
            for step in &mut self.steps[first..] {
                step.late = true;
            }
        }
        if failing > 0 && failing == call.args.len() && call.name != "catch" {
            self.reject(call.usage);
        }
        Ok(promise_of(match handled {
            Some(value) => fulfilled.join(value),
            None => fulfilled,
        }))
    }

    /// A promise certainly rejects. An await ends the path, and a list of
    /// promises ends with it.
    pub(super) fn reject(&mut self, usage: Use) {
        match usage {
            Use::Awaited => self.path.leave(Exit::Throw),
            Use::Joined => self.rejected += 1,
            _ => {}
        }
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
                "Map" | "WeakMap" => Some((Kind::Map, "map")),
                "Set" | "WeakSet" => Some((Kind::Set, "set")),
                "Array" => Some((Kind::Array, "array")),
                "Promise" => {
                    if let Some(Val::Func(c)) = call.arg(0).map(|a| &a.val) {
                        let settle = Arg::object(Kind::Builtin, "resolve".into(), Home::Local);
                        let before = self.path.clone();
                        self.callback(call, c, &[settle.clone(), settle], cx, None)?;
                        // A throw in the executor rejects the promise.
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
                let reads = ["Object.values", "Object.entries", "JSON.stringify"];
                if reads.contains(&path) || path == "structuredClone" {
                    if let Some(value) = call.arg(0) {
                        self.enumerate(call, value, cx)?;
                    }
                }
                let mut out = call.plain();
                match path {
                    "Object.keys" | "Object.values" | "Object.entries" | "Array.from"
                    | "Array.of" => {
                        let label = format!("{}:{}::{path}", call.link.at(), call.link.column);
                        out = Arg {
                            fresh: out.fresh,
                            ..Arg::object(Kind::Array, label, Home::Local)
                        };
                        if path == "Array.from" {
                            let before = self.path.clone();
                            match call.arg(1).map(|a| (a, &a.val)) {
                                Some((_, Val::Func(c))) => {
                                    self.rounds(|e| {
                                        e.callback(call, c, &[], &cx.repeated(false), None)
                                    })?;
                                }
                                Some((a, _)) => self
                                    .rounds(|e| e.unknown_callback(call, a, &cx.repeated(false)))?,
                                None => {}
                            }
                            self.path = before;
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
                    "Promise.resolve" => {
                        out = promise_of(flat(call.arg(0).cloned().unwrap_or_else(Arg::unknown)));
                    }
                    "Promise.reject" => {
                        let caught = cx.caught && matches!(call.usage, Use::Awaited | Use::Joined);
                        let inner = Cx {
                            caught,
                            ..cx.clone()
                        };
                        self.effect(call, &inner, "error", "proven", "rejected promise");
                        self.reject(call.usage);
                        out = promise_of(Arg::unknown());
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
                if path == "Object.assign" {
                    for source in call.args.iter().skip(1) {
                        self.enumerate(call, source, cx)?;
                        self.receive(call, &target, source, cx)?;
                    }
                }
                if let Val::Object(Kind::Literal(shape)) = &target.val {
                    self.epoch += 1;
                    shape.blur();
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
            kind => self
                .effectful(call, kind, "call spelling model", cx)
                .map(Some),
        }
    }

    /// Reading every property of an object runs its getters.
    fn enumerate(&mut self, call: &Call<'a>, value: &Arg<'a>, cx: &Cx) -> Result<()> {
        let Val::Object(Kind::Literal(shape)) = &value.val else {
            return Ok(());
        };
        for c in shape.any_getter() {
            let link = call.link.clone();
            if value.exact {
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

    /// Copied properties run the setters of the target.
    fn receive(
        &mut self,
        call: &Call<'a>,
        target: &Arg<'a>,
        source: &Arg<'a>,
        cx: &Cx,
    ) -> Result<()> {
        let Val::Object(Kind::Literal(shape)) = &target.val else {
            return Ok(());
        };
        let inner = cx.guarded("the source has this property");
        for name in shape.names() {
            let value = match &source.val {
                Val::Object(Kind::Literal(from)) if !from.is_open() => match from.prop(&name) {
                    Some(value) => value,
                    None if from.has_getter(&name) => Arg::unknown(),
                    None => continue,
                },
                Val::Undefined | Val::Null => continue,
                _ => Arg::unknown(),
            };
            for c in shape.setters(&name) {
                let args = std::slice::from_ref(&value);
                self.aside(&source.sources(), |e| {
                    e.accessor(&c, target, args, call.link.clone(), &inner)
                })?;
            }
        }
        Ok(())
    }

    /// `new Request(input, options)`. Options win over those of the input.
    fn request_of(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let shape = self.shape();
        match call.arg(0) {
            Some(a) => match &a.val {
                Val::Object(Kind::Request(from)) => {
                    for (name, value) in from.entries() {
                        shape.put(&name, value);
                    }
                    if from.is_open() {
                        shape.publish();
                    }
                }
                Val::Str(_) | Val::Object(Kind::Builtin) => shape.put("url", a.clone()),
                // It can be another request.
                _ => shape.publish(),
            },
            None => shape.publish(),
        }
        if let Some(options) = call.arg(1) {
            match &options.val {
                Val::Object(Kind::Literal(from)) => {
                    self.enumerate(call, options, cx)?;
                    for (name, value) in from.entries() {
                        shape.put(&name, value);
                    }
                    if from.is_open() || !options.exact {
                        shape.blur();
                    }
                }
                Val::Undefined => {}
                _ => shape.blur(),
            }
        }
        let mut out = call.plain();
        out.val = Val::Object(Kind::Request(shape));
        out.exact = true;
        Ok(out)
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

/// A promise never fulfills with another promise.
fn flat(value: Arg) -> Arg {
    match value.val {
        Val::Object(Kind::Promise(inner)) => (*inner).clone(),
        _ => value,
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
