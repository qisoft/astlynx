//! Outgoing requests: address, method, identity and what they vary with.
use super::{calls::Call, *};

impl<'a> Engine<'a, '_, '_> {
    /// Method, address, identity and changing inputs of an outgoing effect.
    pub(super) fn request(&self, call: &Call<'a>, kind: &str) -> Map<String, Value> {
        let mut out = Map::new();
        let all: BTreeSet<_> = call.args.iter().flat_map(Arg::sources).collect();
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
            _ => call.args.clone(),
        };
        let mut keys = vec![];
        for a in &args {
            identities(a, true, &mut vec![], &mut keys);
        }
        // A request can also carry a plain number for its logs.
        keys.sort_by_key(|(key, ..)| !key.to_ascii_lowercase().contains("idempoten"));
        if kind == "network" {
            out.insert("method".into(), json!(verb(&call.name, &args)));
            let url = match args.first().map(|a| &a.val) {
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
                json!({"key":&*key,"varies_with":fresh,"may_vary_with":unsure,"repeat":repeat}),
            );
        }
        out
    }

    /// `new Request(input, options)`.
    pub(super) fn request_of(&mut self, call: &Call<'a>, cx: &Cx) -> Result<Arg<'a>> {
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
            self.enumerate(call, options, cx)?;
            overlay(&shape, options);
        }
        let mut out = call.plain();
        out.val = Val::Object(Kind::Request(shape));
        out.exact = true;
        Ok(out)
    }
}

/// Options win over those that are already there. An undefined one does not.
fn overlay<'a>(shape: &Shape<'a>, options: &Arg<'a>) {
    let from = match &options.val {
        Val::Undefined | Val::Null => return,
        Val::Object(Kind::Literal(from) | Kind::Request(from)) => from,
        _ => return shape.blur(),
    };
    for name in from.names() {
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
        shape.blur();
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
