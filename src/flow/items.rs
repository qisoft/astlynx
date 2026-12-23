//! Items of arrays, maps and sets. A walk keeps them because a function or an
//! object in a list can still run or change after it was put there.
use super::*;

/// Items that a container keeps apart. The last one stands for the rest.
const MAX_ITEMS: usize = 64;

/// The name is the position of an item that a list keeps apart.
pub(super) fn position(name: &str) -> Option<usize> {
    let at = name.parse::<usize>().ok()?;
    (at < MAX_ITEMS - 1 && at.to_string() == name).then_some(at)
}

impl<'a> Engine<'a, '_, '_> {
    /// Nothing but this walk has changed the container, so it has these items
    /// only.
    fn listed(&self, object: &Arg<'a>, items: &Shape<'a>) -> bool {
        let era = self.here.era;
        let fresh = era == 0 || !items.is_older(era);
        object.home == Home::Local && !items.is_open() && fresh
    }

    /// A container that is certainly empty.
    pub(super) fn vacant(&self, object: &Arg<'a>) -> bool {
        let items = object.items();
        items.is_some_and(|items| object.exact && !items.holds() && self.listed(object, items))
    }

    /// The items if they are all there is.
    pub(super) fn every_item(&self, object: &Arg<'a>) -> Option<Vec<Arg<'a>>> {
        let items = object
            .items()
            .filter(|i| object.exact && self.listed(object, i))?;
        let all = items.entries();
        (all.len() < MAX_ITEMS).then(|| all.into_iter().map(|(_, item)| item).collect())
    }

    /// The items with their positions, without the missing ones.
    pub(super) fn present_items(&self, object: &Arg<'a>) -> Option<Vec<(usize, Arg<'a>)>> {
        let all = self.every_item(object)?.into_iter().enumerate();
        let missing = |at: usize| {
            object
                .items()
                .is_some_and(|items| items.is_hole(&at.to_string()))
        };
        Some(all.filter(|(at, _)| !missing(*at)).collect())
    }

    /// Fewest and most items that a method of a list passes to its callback.
    pub(super) fn visited(&self, object: &Arg<'a>, method: &str) -> (usize, usize) {
        let Some(all) = self.every_item(object) else {
            return (0, usize::MAX);
        };
        if matches!(method, "sort" | "toSorted") {
            // Missing and undefined items go to the end without a comparison.
            let count = |known: fn(Option<bool>) -> bool| {
                all.iter().filter(|item| known(item.missing())).count()
            };
            return (count(|m| m == Some(false)), count(|m| m != Some(true)));
        }
        let count = match method.starts_with("find") {
            true => all.len(),
            false => self.present_items(object).map_or(0, |all| all.len()),
        };
        (count, count)
    }

    pub(super) fn element_at(&self, object: &Arg<'a>, at: usize) -> Arg<'a> {
        self.element(object, Some(&Arg::new(Val::Num(at as f64))))
    }

    /// The item with this key, which may be missing. Without a key it is the
    /// item of some round over all of them.
    pub(super) fn element(&self, object: &Arg<'a>, key: Option<&Arg<'a>>) -> Arg<'a> {
        let part = object.part("[]");
        let Some(items) = object.items().filter(|i| i.holds()) else {
            return part;
        };
        if let Some(Val::Num(at)) = key.map(|k| &k.val) {
            // One of several lists still has its items in their places.
            if self.listed(object, items) && *at < (MAX_ITEMS - 1) as f64 {
                let item = items.prop(&at.to_string());
                let mut item = item.unwrap_or_else(|| Arg::new(Val::Undefined));
                if !(items.parts().is_empty() || item.exact) {
                    item.fresh.extend(object.choosing());
                }
                return item;
            }
        }
        let all = self.every_item(object);
        let missing = Arg::new(Val::Undefined);
        let other = match (&all, key) {
            (None, _) => Some(part.clone()),
            (_, Some(_)) => Some(missing),
            _ => None,
        };
        let held = items.entries().into_iter().map(|(_, item)| item);
        let Some(mut out) = held.chain(other).reduce(Arg::join) else {
            return part;
        };
        out.fresh.extend(part.fresh);
        if matches!(out.val, Val::Unknown) {
            (out.id, out.home) = (part.id, part.home.max(out.home));
        }
        out
    }

    /// Put a value into a container.
    pub(super) fn hold(&mut self, items: &Rc<Shape<'a>>, value: &Arg<'a>) {
        if !items.parts().is_empty() {
            for part in items.parts() {
                self.hold(part, value);
            }
            return;
        }
        let at = items.len().min(MAX_ITEMS - 1).to_string();
        let value = match items.prop(&at) {
            Some(old) => old.join(value.clone()),
            None => value.clone(),
        };
        self.define(items, at.into(), value);
    }

    /// An entry of a map, or of a list with its positions.
    pub(super) fn pair(&mut self, key: Arg<'a>, value: Arg<'a>) -> Arg<'a> {
        let items = self.shape();
        let mut out = Arg::object(Kind::Array(items.clone()), String::new(), Home::Local);
        out.fresh = key.sources();
        out.fresh.extend(value.sources());
        self.hold(&items, &key);
        self.hold(&items, &value);
        out
    }

    /// Value and key of some entry of a map.
    pub(super) fn entry(&self, map: &Arg<'a>) -> (Arg<'a>, Arg<'a>) {
        let entry = self.element(map, None);
        match entry.items() {
            Some(_) => (self.element_at(&entry, 1), self.element_at(&entry, 0)),
            None => (entry, Arg::unknown()),
        }
    }

    /// The items behind the first ones, as `...rest` of a pattern gets them.
    pub(super) fn tail(&mut self, list: &Arg<'a>, skip: usize, at: String) -> Arg<'a> {
        let items = self.shape();
        match self.every_item(list) {
            Some(all) => all.iter().skip(skip).for_each(|a| self.hold(&items, a)),
            None => {
                // Their positions are not known.
                items.publish();
                let held = list.items().map(|i| i.entries()).unwrap_or_default();
                held.iter().for_each(|(_, a)| self.hold(&items, a));
                self.hold(&items, &list.part("[]"));
            }
        }
        let mut out = Arg::object(Kind::Array(items), at, Home::Local);
        out.fresh = list.sources();
        out
    }

    /// Put the items of another value into a container.
    pub(super) fn hold_items(&mut self, items: &Rc<Shape<'a>>, from: &Arg<'a>) {
        if self.every_item(from).is_none() {
            items.publish();
        }
        for (_, item) in from.items().map(|i| i.entries()).unwrap_or_default() {
            self.hold(items, &item);
        }
    }
}
