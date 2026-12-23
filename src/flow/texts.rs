//! Objects that become plain values. Their own methods decide what arrives.
use super::{calls::Call, walk::Use, *};

/// Lists in lists that a conversion follows.
const DEPTH: usize = 4;

impl<'a> Engine<'a, '_, '_> {
    /// A template or a function such as `String` asks for a text first, an
    /// operator for `valueOf`.
    pub(super) fn converted(
        &mut self,
        value: &Arg<'a>,
        text: bool,
        link: &Link,
        cx: &Cx,
    ) -> Result<Arg<'a>> {
        self.converted_at(value, text, link, cx, 0)
    }

    fn converted_at(
        &mut self,
        value: &Arg<'a>,
        text: bool,
        link: &Link,
        cx: &Cx,
        depth: usize,
    ) -> Result<Arg<'a>> {
        if self.path.dead {
            return Ok(Arg::unknown());
        }
        if let Some(parts) = value.either() {
            return self.each_part((value, &parts), "the value", cx, |e, part, cx| {
                e.converted_at(part, text, link, cx, depth)
            });
        }
        let mut out = Arg {
            fresh: value.sources(),
            ..Arg::new(Val::Object(Kind::Builtin))
        };
        let shape = match &value.val {
            Val::Object(Kind::Array(items)) => {
                self.work += 1 + items.len();
                if depth >= DEPTH || self.work > MAX_WORK {
                    self.limited = true;
                    out.fresh.extend(Arg::unknown().fresh);
                    return Ok(out);
                }
                for (_, item) in items.entries() {
                    let item = self.converted_at(&item, true, link, cx, depth + 1)?;
                    out.fresh.extend(item.sources());
                }
                return Ok(out);
            }
            Val::Object(Kind::Literal(shape)) => Some(shape.clone()),
            Val::Object(Kind::Instance(..)) => None,
            _ => return Ok(value.clone()),
        };
        let order = match text {
            true => ["Symbol.toPrimitive", "toString", "valueOf"],
            false => ["Symbol.toPrimitive", "valueOf", "toString"],
        };
        for name in order {
            let found = self.member(value, name);
            let hidden = shape.as_ref().is_some_and(|s| s.has_getter(name));
            // Every object has a method for texts, which hides `valueOf`.
            let last = text && name == "toString";
            let Val::Func(c) = &found.val else {
                let several = matches!(found.val, Val::Any(_));
                if hidden || several {
                    // Nobody knows which method it is.
                    self.limited = true;
                    out.fresh.extend(Arg::unknown().fresh);
                }
                match last {
                    true => break,
                    false => continue,
                }
            };
            let this = Some(value.clone());
            let run = |e: &mut Self, cx: &Cx| {
                let (def, scope) = (c.def.clone(), c.scope.clone());
                e.enter_call(&def, scope, this, &[], link.clone(), cx, Use::Value)
            };
            if !(value.exact && found.exact) {
                let inner = cx.guarded("the object has this method");
                let given = self.aside(&value.sources(), |e| run(e, &inner))?;
                out.fresh.extend(given.sources());
                continue;
            }
            let given = run(self, cx)?;
            if given.state().is_some() && name != "Symbol.toPrimitive" {
                // Another object is no result. The next method gets its turn.
                continue;
            }
            return Ok(Arg {
                fresh: given.sources(),
                ..given
            });
        }
        if shape.is_some_and(|shape| shape.is_open()) {
            out.fresh.extend(Arg::unknown().fresh);
        }
        Ok(out)
    }

    /// The first argument of a built-in that only takes a plain value.
    pub(super) fn plain_argument(
        &mut self,
        call: &Call<'a>,
        path: &str,
        cx: &Cx,
    ) -> Result<Option<Arg<'a>>> {
        let text = matches!(
            path,
            "String"
                | "encodeURIComponent"
                | "encodeURI"
                | "decodeURIComponent"
                | "decodeURI"
                | "parseInt"
                | "parseFloat"
                | "btoa"
                | "atob"
        );
        if !(text || path == "Number" || path == "BigInt") {
            return Ok(None);
        }
        let Some(value) = call.arg(0).cloned() else {
            return Ok(None);
        };
        self.converted(&value, text, &call.link, cx).map(Some)
    }
}
