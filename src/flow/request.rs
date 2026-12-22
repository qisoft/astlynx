//! Outgoing requests: address, method, identity and what they vary with.
use super::{calls::Call, *};

impl<'a> Engine<'a, '_, '_> {
    /// Method, address, identity and changing inputs of an outgoing effect.
    pub(super) fn request(&self, call: &Call<'a>, kind: &str) -> Map<String, Value> {
        let mut out = Map::new();
        // The platform ignores everything behind the options.
        let given = match call.fetch {
            true => &call.args[..call.args.len().min(2)],
            false => &call.args[..],
        };
        let all: BTreeSet<_> = given.iter().flat_map(Arg::sources).collect();
        let (unsure, fresh): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| s.starts_with(MAYBE));
        for (key, list) in [("varies_with", fresh), ("may_vary_with", unsure)] {
            if !list.is_empty() {
                out.insert(key.into(), json!(list));
            }
        }
        // What is sent, once the options of the call have replaced those of a
        // request object.
        let args = match call.arg(0) {
            Some(first) if matches!(first.val, Val::Object(Kind::Request(_))) => {
                let shape = Rc::new(Shape::default());
                overlay(&shape, first);
                if let Some(options) = call.arg(1) {
                    overlay(&shape, options);
                }
                let sent = Val::Object(Kind::Request(shape));
                vec![Arg {
                    val: sent,
                    ..first.clone()
                }]
            }
            _ => given.to_vec(),
        };
        let mut keys = vec![];
        match call.fetch {
            // Only its headers leave the process, each as a text.
            true => {
                let options = args.iter().filter_map(|a| Some((a.exact, sent(a)?)));
                let mut options = options.filter_map(|(e, s)| Some((e, s.prop("headers")?)));
                if let Some((exact, headers)) = options.next() {
                    let all = sent(&headers).map(|shape| shape.entries());
                    let all = all.into_iter().flatten();
                    let all = all.filter(|(name, _)| builtin::identity(name));
                    keys.extend(all.map(|(name, v)| (name, v, exact && headers.exact)));
                }
            }
            false => {
                for a in &args {
                    identities(a, true, &mut vec![], &mut keys);
                }
            }
        }
        // A request can also carry a plain number for its logs.
        let plain = |key: &str| !key.to_ascii_lowercase().contains("idempoten");
        keys.sort_by_key(|(key, ..)| plain(key));
        if kind == "network" {
            out.insert(
                "method".into(),
                json!(verb(if call.fetch { "fetch" } else { &call.name }, &args)),
            );
            let url = match args.first().map(|a| &a.val) {
                Some(Val::Object(Kind::Request(request))) => request.prop("url").map(|u| u.val),
                known => known.cloned(),
            };
            if let Some(Val::Str(url)) = url {
                out.insert("url".into(), json!(compact(&url, 80)));
            }
        }
        if let Some((key, ..)) = keys.first().cloned() {
            // Nobody here knows which of several keys the service looks at.
            keys.retain(|(other, ..)| plain(other) == plain(&key));
            let all: BTreeSet<_> = keys.iter().flat_map(|(_, v, _)| v.sources()).collect();
            let (unsure, fresh): (Vec<_>, Vec<_>) =
                all.into_iter().partition(|s| s.starts_with(MAYBE));
            // Stable only if arguments and constants are all there is.
            let known = |value: &Arg| {
                value.constant()
                    || value.home == Home::Argument
                    || matches!(value.val, Val::Object(Kind::Builtin))
            };
            let mut each = keys.iter();
            let stable = each.all(|(_, v, always)| *always && v.exact_text() && known(v));
            let varies = |(_, v, _): &(Rc<str>, Arg, bool)| {
                v.sources().iter().any(|s| !s.starts_with(MAYBE))
            };
            let repeat = if keys.iter().all(varies) {
                "a repeated call can send another key"
            } else if stable && fresh.is_empty() && unsure.is_empty() {
                "a repeated call sends the same key for equal arguments"
            } else {
                "unknown whether a repeated call sends the same key"
            };
            out.insert(
                "identity".into(),
                json!({"key":&*key,"varies_with":fresh,"may_vary_with":unsure,"repeat":repeat}),
            );
        }
        out
    }

    /// The options as the platform reads them, which runs their getters. It
    /// ignores properties that it does not know.
    pub(super) fn options(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Call<'a>> {
        let mut call = Call {
            fetch: true,
            ..call.clone()
        };
        let Some(given) = call.args.get(1).cloned() else {
            return Ok(call);
        };
        call.args[1] = self.settled(&call, &given, Some(OPTIONS), cx)?;
        Ok(call)
    }

    /// The object with the values of its getters.
    fn settled(
        &mut self,
        call: &Call<'a>,
        object: &Arg<'a>,
        names: Option<&[&str]>,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        let Val::Object(Kind::Literal(shape)) = &object.val else {
            return Ok(object.clone());
        };
        let own = shape.names();
        let all: Vec<Rc<str>> = match names {
            Some(names) => names.iter().map(|n| Rc::from(*n)).collect(),
            None => own.clone(),
        };
        let runs = |value: Arg<'a>| {
            let shape = value.shared();
            shape.is_some_and(|shape| !shape.any_getter().is_empty())
        };
        let nested = names.is_some() && shape.prop("headers").is_some_and(runs);
        if !nested && !all.iter().any(|name| shape.has_getter(name)) {
            return Ok(object.clone());
        }
        let next = self.shape();
        if shape.is_open() {
            next.publish();
        }
        for name in all {
            if self.path.dead {
                break;
            }
            let mut value = shape.prop(&name);
            let getters = shape.getters(&name);
            let certain = object.exact && getters.len() == 1 && !shape.is_loose(&name);
            for c in &getters {
                let link = call.link.clone();
                if certain {
                    value = Some(self.accessor(c, object, &[], link, cx)?);
                    continue;
                }
                let inner = cx.guarded("the object has this accessor");
                let found = self.aside(&object.sources(), |e| {
                    e.accessor(c, object, &[], link, &inner)
                })?;
                value = Some(value.unwrap_or_else(Arg::unknown).join(found));
            }
            if let Some(mut value) = value {
                if names.is_some() && &*name == "headers" {
                    let inner = match object.exact {
                        true => cx.clone(),
                        false => cx.guarded("the object has headers"),
                    };
                    value = self.settled(call, &value, None, &inner)?;
                }
                next.put(name, value);
            }
        }
        Ok(Arg {
            val: Val::Object(Kind::Literal(next)),
            ..object.clone()
        })
    }

    /// `new Request(input, options)`.
    pub(super) fn request_of(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
        let call = &self.options(call, cx)?;
        if self.path.dead {
            return Ok(Arg::unknown());
        }
        let shape = self.shape();
        match call.arg(0) {
            Some(a) if matches!(a.val, Val::Object(Kind::Request(_))) => overlay(&shape, a),
            Some(a) if matches!(a.val, Val::Str(_) | Val::Object(Kind::Builtin)) => {
                shape.put("url".into(), a.clone())
            }
            // It can be another request.
            _ => shape.publish(),
        }
        if let Some(options) = call.arg(1) {
            overlay(&shape, options);
        }
        // It keeps a copy, so later writes to the given object do not arrive.
        if let Some(headers) = shape.prop("headers") {
            if let Val::Object(Kind::Literal(given)) = &headers.val {
                let copy = self.shape();
                given.copy_to(&copy);
                let val = Val::Object(Kind::Literal(copy));
                shape.put("headers".into(), Arg { val, ..headers });
            }
        }
        let mut out = call.plain();
        out.val = Val::Object(Kind::Request(shape));
        out.exact = true;
        Ok(out)
    }
}

/// What the platform reads from the options of a request, in the order of Node.
const OPTIONS: &[&str] = &[
    "method",
    "headers",
    "body",
    "referrer",
    "referrerPolicy",
    "mode",
    "credentials",
    "cache",
    "redirect",
    "integrity",
    "keepalive",
    "signal",
    "window",
    "duplex",
    "priority",
];

/// The options in an argument of a request.
fn sent<'s, 'a>(value: &'s Arg<'a>) -> Option<&'s Rc<Shape<'a>>> {
    match &value.val {
        Val::Object(Kind::Literal(shape) | Kind::Request(shape)) => Some(shape),
        _ => None,
    }
}

/// Options win over those that are already there. An undefined one does not. Only
/// another request has an address as well.
fn overlay<'a>(shape: &Shape<'a>, options: &Arg<'a>) {
    let forget = || {
        let url = shape.prop("url");
        shape.blur();
        if let Some(url) = url {
            shape.put("url".into(), url);
        }
    };
    let (from, plain) = match &options.val {
        Val::Undefined | Val::Null => return,
        Val::Object(Kind::Literal(from)) => (from, true),
        Val::Object(Kind::Request(from)) => (from, false),
        _ => return forget(),
    };
    let known = |name: &Rc<str>| !plain || OPTIONS.contains(&&**name);
    for name in from.names().into_iter().filter(known) {
        let value = from.prop(&name).unwrap_or_else(Arg::unknown);
        let old = || {
            let old = shape.prop(&name);
            old.unwrap_or_else(|| match shape.is_open() {
                true => Arg::unknown(),
                false => Arg::new(Val::Undefined),
            })
        };
        match value.missing() {
            Some(true) => {}
            Some(false) => shape.put(name, value),
            None => {
                let either = old().join(value);
                shape.put(name, either)
            }
        }
    }
    if from.is_open() || !options.exact {
        match plain {
            true => forget(),
            false => shape.blur(),
        }
    }
}

/// Identity keys in an argument. The flag tells whether they are always sent.
fn identities<'a>(
    value: &Arg<'a>,
    always: bool,
    seen: &mut Vec<*const Shape<'a>>,
    out: &mut Vec<(Rc<str>, Arg<'a>, bool)>,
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

/// The HTTP method of a request, as far as its arguments tell.
fn verb(name: &str, args: &[Arg]) -> String {
    let name = name.to_ascii_uppercase();
    if name == "SENDBEACON" {
        return "POST".into();
    }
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
    for (i, a) in args.iter().enumerate().rev() {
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
