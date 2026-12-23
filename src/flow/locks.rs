//! Objects that refuse changes: frozen, sealed, or closed for new properties.
use super::{calls::Call, members::Member, *};

/// The reason of a write that an object refuses.
pub(super) const FIXED: &str = "changes a property that cannot change";

/// How a method of a list fails.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Failure {
    /// Before it has changed anything.
    AtOnce,
    /// Some items have moved by then.
    Halfway,
}

impl<'a> Engine<'a, '_, '_> {
    /// `Object.freeze` and its relatives, which all return the object.
    pub(super) fn locks(&mut self, path: &str, object: &Arg<'a>, cx: &Cx) {
        let lock = match path.rsplit('.').next() {
            Some("freeze") => Lock::Frozen,
            Some("seal") => Lock::Sealed,
            _ => Lock::Fixed,
        };
        for part in object.either().iter().flat_map(|all| all.iter()) {
            if let Some(shape) = part.state() {
                shape.lock(lock, false);
            }
        }
        if let Some(shape) = object.state() {
            shape.lock(lock, object.exact && self.certain(shape, cx));
        }
    }

    /// Writing the property fails. None if it only may. Without a name it can be
    /// any property. A setter decides on its own.
    pub(super) fn refuses(&mut self, object: &Arg<'a>, name: Option<&str>) -> Option<bool> {
        let refuses = match &object.val {
            Val::Object(Kind::Instance(class, open, _)) => {
                let class = class.clone();
                let member = name.and_then(|name| self.class_member(&class, name, true));
                match (member, name, object.state()) {
                    // Private fields are no properties.
                    (_, Some(name), _) if name.starts_with('#') => Some(false),
                    (Some(Member::Method(_, kind)), Some(name), _)
                        if kind != MethodDefinitionKind::Method =>
                    {
                        Some(self.blocks(object, name, kind))
                    }
                    (_, _, None) => Some(false),
                    (_, None, Some(state)) => any(state),
                    (Some(Member::Method(..)), Some(name), Some(state)) => state.refuses(name),
                    // The class declares it, so the object has it.
                    (Some(_), _, Some(state)) if !state.may_be(Lock::Frozen) => Some(false),
                    (Some(_), _, Some(state)) => state.is(Lock::Frozen).then_some(true),
                    (None, Some(name), Some(state)) => {
                        let vague = *open || class.class.super_class.is_some();
                        let refuses = state.refuses(name);
                        refuses.filter(|no| !(*no && vague) || state.is(Lock::Frozen))
                    }
                }
            }
            Val::Class(class) => {
                let class = class.clone();
                let member = name.and_then(|name| self.static_member(&class, name, true));
                match (member, name) {
                    (Some(Member::Method(_, kind)), Some(name)) => {
                        Some(self.blocks(object, name, kind))
                    }
                    _ => Some(false),
                }
            }
            Val::Object(kind) => match (object.shared(), name) {
                (None, _) => Some(false),
                (Some(shape), Some(name))
                    if matches!(kind, Kind::Literal(_)) || position(kind, name) =>
                {
                    shape.refuses(name)
                }
                // Some engines let an empty list keep its length.
                (Some(shape), Some("length")) if !shape.holds() => {
                    (!shape.may_be(Lock::Frozen)).then_some(false)
                }
                // An array has a length besides its items.
                (Some(shape), _) => any(shape),
            },
            _ => Some(false),
        };
        refuses.filter(|refuses| !refuses || object.exact)
    }

    /// Deleting the property fails. None if it only may.
    pub(super) fn keeps(&mut self, object: &Arg<'a>, name: Option<&str>) -> Option<bool> {
        let Some(shape) = object.state() else {
            return Some(false);
        };
        if !shape.may_be(Lock::Sealed) {
            return Some(false);
        }
        let keeps = match (&object.val, name) {
            (Val::Object(Kind::Literal(_)), Some(name)) => shape.keeps(name),
            (Val::Object(kind), Some(name)) if position(kind, name) => shape.keeps(name),
            (Val::Object(Kind::Instance(class, ..)), Some(name)) => {
                let (class, shape) = (class.clone(), shape.clone());
                match self.class_member(&class, name, false) {
                    Some(Member::Method(..)) => None,
                    Some(_) if shape.is(Lock::Sealed) && !shape.is_doubted(name) => Some(true),
                    _ => shape.keeps(name).filter(|keeps| *keeps),
                }
            }
            _ => None,
        };
        keeps.filter(|keeps| !keeps || object.exact)
    }

    /// A method that changes an array which is locked. None if it may work.
    pub(super) fn list_fails(&self, call: &Call<'a>, list: &Arg<'a>) -> Option<Failure> {
        let shape = list.items().filter(|_| list.exact)?;
        let all = self.every_item(list);
        let count = all.map(|all| all.len());
        let some = count.is_some_and(|count| count > 0);
        let whole = !shape.has_holes();
        let adds = !call.args.is_empty() && !matches!(call.args[0].val, Val::Rest);
        let fails = match call.name.as_str() {
            "push" | "unshift" if adds => shape.is(Lock::Fixed),
            // They write the length whatever they do. Some engines do not if
            // the list is empty.
            "push" | "unshift" | "pop" | "shift" | "splice" if shape.is(Lock::Frozen) => some,
            "pop" => shape.is(Lock::Sealed) && some && whole,
            "shift" if shape.is(Lock::Sealed) && some && whole => {
                return Some(match count {
                    Some(1) => Failure::AtOnce,
                    _ => Failure::Halfway,
                });
            }
            "fill" | "copyWithin" => {
                shape.is(Lock::Frozen)
                    && whole
                    && count.is_some_and(|count| touches(&call.name, &call.args, count))
            }
            "sort" | "reverse" => {
                shape.is(Lock::Frozen) && count.is_some_and(|count| count > 1) && whole
            }
            _ => false,
        };
        fails.then_some(Failure::AtOnce)
    }
}

/// The call writes at least one item of a list with this length.
fn touches(method: &str, args: &[Arg], count: usize) -> bool {
    let count = count as f64;
    let at = |i: usize, missing: f64| match args.get(i).map(|a| &a.val) {
        None | Some(Val::Undefined) => Some(missing),
        Some(Val::Num(n)) if n.is_nan() => Some(0.0),
        Some(Val::Num(n)) if *n < 0.0 => Some((count + n.trunc()).max(0.0)),
        Some(Val::Num(n)) => Some(n.trunc().min(count)),
        _ => None,
    };
    let (start, end) = (at(1, 0.0), at(2, count));
    match (method, start.zip(end), at(0, 0.0)) {
        ("fill", Some((start, end)), _) => end > start,
        ("copyWithin", Some((start, end)), Some(to)) => (end - start).min(count - to) > 0.0,
        _ => false,
    }
}

/// Writing some property that has no known name.
fn any(shape: &Shape) -> Option<bool> {
    match shape.may_be(Lock::Fixed) {
        false => Some(false),
        true => (shape.is(Lock::Frozen) && shape.any_setter().is_empty()).then_some(true),
    }
}

/// The name is a position in an array.
fn position(kind: &Kind, name: &str) -> bool {
    matches!(kind, Kind::Array(_)) && items::position(name).is_some()
}
