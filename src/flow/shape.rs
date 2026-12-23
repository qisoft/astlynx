//! Properties of the objects that a walk creates. Containers use the same
//! table for their items.
use super::*;

/// Known properties of an object literal, or of one of several literals.
#[derive(Default)]
pub(crate) struct Shape<'a> {
    props: RefCell<HashMap<Rc<str>, Arg<'a>>>,
    getters: RefCell<HashMap<Rc<str>, Rc<Closure<'a>>>>,
    setters: RefCell<HashMap<Rc<str>, Rc<Closure<'a>>>>,
    order: RefCell<Vec<Rc<str>>>,
    /// Other properties may exist.
    open: Cell<bool>,
    /// Accessors that some way through the code removed or replaced.
    loose: RefCell<HashSet<Rc<str>>>,
    /// Properties that some way through the code, or code that runs later, has
    /// written.
    doubted: RefCell<HashSet<Rc<str>>>,
    /// More objects may be behind it than the walk follows.
    cut: bool,
    lock: Cell<Lock>,
    /// Items of an array that are missing. A loop over the array sees them as
    /// undefined, and most of its methods leave them out.
    holes: Cell<usize>,
    /// Stands for an object that was not found. Nothing is ever known of it.
    blind: bool,
    /// What values that no property stands for depend on.
    mixed: RefCell<BTreeSet<String>>,
    /// Where the walk was when it created the object.
    pub born: Point,
    /// The object is one of these. Its own tables stay empty, so a change
    /// through any name of an object is visible through all of them.
    either: Vec<Rc<Shape<'a>>>,
}

/// Whether the object was frozen or sealed.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) enum Lock {
    #[default]
    Open,
    /// On some way through the code.
    Maybe,
    /// It gets no new properties.
    Sealed,
    Frozen,
}

/// A place in the walk, as far as it matters for objects.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Point {
    /// The alternative. Code in another one may run without this one.
    pub region: usize,
    /// The activation.
    pub frame: usize,
    /// The round or the later call. Others may have run in between.
    pub era: usize,
}

impl<'a> Shape<'a> {
    pub fn at(born: Point) -> Self {
        Self {
            born,
            ..Self::default()
        }
    }
    pub fn unknown() -> Self {
        Self {
            open: Cell::new(true),
            blind: true,
            ..Self::default()
        }
    }
    /// Another object that has got the same properties.
    pub fn twin(&self, born: Point) -> Rc<Self> {
        Rc::new(Self {
            props: self.props.clone(),
            getters: self.getters.clone(),
            setters: self.setters.clone(),
            order: self.order.clone(),
            open: self.open.clone(),
            loose: self.loose.clone(),
            doubted: self.doubted.clone(),
            cut: self.cut,
            lock: self.lock.clone(),
            holes: self.holes.clone(),
            blind: self.blind,
            mixed: self.mixed.clone(),
            born,
            either: self.either.clone(),
        })
    }
    /// Another value for a property that is there.
    pub fn replace(&self, name: &str, value: Arg<'a>) {
        if let Some(old) = self.props.borrow_mut().get_mut(name) {
            *old = value;
        }
    }
    /// Objects can refer to each other. Nothing else would release them.
    pub fn clear(&self) {
        self.props.take();
        self.getters.take();
        self.setters.take();
    }
    pub fn one_of(all: [&Rc<Shape<'a>>; 2]) -> Self {
        let mut either: Vec<Rc<Shape<'a>>> = vec![];
        let mut cut = all.iter().any(|shape| shape.cut);
        for shape in all {
            let parts = match shape.either.is_empty() {
                true => std::slice::from_ref(shape),
                false => &shape.either[..],
            };
            for part in parts {
                let known = either
                    .iter()
                    .any(|p| Rc::ptr_eq(p, part) || p.blind && part.blind);
                if !known {
                    either.push(part.clone());
                }
            }
        }
        if either.len() > ALTERNATIVES {
            // Too many to follow. None of them is known any more.
            either.iter().for_each(|p| p.blur());
            either.truncate(1);
            either.push(Rc::new(Self::unknown()));
            cut = true;
        }
        Self {
            either,
            cut,
            ..Self::default()
        }
    }
    /// Other properties than the named ones may exist.
    pub fn is_open(&self) -> bool {
        self.open.get() || self.either.iter().any(|p| p.is_open())
    }
    /// The accessor may be gone.
    pub fn is_loose(&self, name: &str) -> bool {
        self.loose.borrow().contains(name) || self.either.iter().any(|p| p.is_loose(name))
    }
    /// The property may be missing although its value is known.
    pub fn is_doubted(&self, name: &str) -> bool {
        self.doubted.borrow().contains(name) || !self.either.is_empty()
    }
    pub fn doubt(&self, name: &str) {
        self.doubted.borrow_mut().insert(name.into());
    }
    pub fn is_cut(&self) -> bool {
        self.cut
    }
    pub fn lock(&self, lock: Lock) {
        let lock = match (self.lock.get(), lock) {
            // Nothing takes it back.
            (known @ (Lock::Frozen | Lock::Sealed), Lock::Maybe) => known,
            (Lock::Frozen, _) => Lock::Frozen,
            (_, lock) => lock,
        };
        self.lock.set(lock);
        self.either.iter().for_each(|p| p.lock(Lock::Maybe));
    }
    pub fn is_locked(&self) -> bool {
        self.lock.get() != Lock::Open || self.either.iter().any(|p| p.is_locked())
    }
    /// Nothing in it can change.
    pub fn is_frozen(&self) -> bool {
        self.lock.get() == Lock::Frozen
    }
    /// No property can be added.
    pub fn is_sealed(&self) -> bool {
        matches!(self.lock.get(), Lock::Sealed | Lock::Frozen)
    }
    /// The property is there and nothing can delete it.
    pub fn keeps(&self, name: &str) -> bool {
        let known = self.props.borrow().contains_key(name) && !self.is_doubted(name);
        self.is_sealed() && !self.is_loose(name) && (known || self.has_accessor(name))
    }
    /// Writing the property fails. None if it only may.
    pub fn refuses(&self, name: &str) -> Option<bool> {
        if !self.either.is_empty() || self.is_loose(name) {
            return (!self.is_locked()).then_some(false);
        }
        if self.has_accessor(name) {
            return Some(self.setters(name).is_empty());
        }
        let missing = match self.props.borrow().contains_key(name) {
            true => self.is_doubted(name).then_some(false),
            false => Some(!self.is_open()),
        };
        match (self.lock.get(), missing) {
            (Lock::Open, _) | (Lock::Sealed, None) => Some(false),
            (Lock::Frozen, _) | (Lock::Sealed, Some(true)) => Some(true),
            _ => None,
        }
    }
    /// The object may have been created in another round.
    pub fn is_older(&self, era: usize) -> bool {
        match self.either.is_empty() {
            true => self.born.era != era,
            false => self.either.iter().any(|p| p.is_older(era)),
        }
    }
    /// Other code can add properties from now on.
    pub fn publish(&self) {
        self.open.set(true);
        self.either.iter().for_each(|p| p.publish());
    }
    /// The objects that this one may be.
    pub fn parts(&self) -> &[Rc<Shape<'a>>] {
        &self.either
    }
    pub fn hole(&self) {
        self.holes.set(self.holes.get() + 1);
    }
    pub fn holes(&self) -> usize {
        self.holes.get()
    }
    pub fn len(&self) -> usize {
        self.order.borrow().len()
    }
    /// Some property is known.
    pub fn holds(&self) -> bool {
        !self.order.borrow().is_empty() || self.either.iter().any(|p| p.holds())
    }
    /// The value of a data property that is known to exist somewhere.
    pub fn prop(&self, name: &str) -> Option<Arg<'a>> {
        if self.either.is_empty() {
            return self.props.borrow().get(name).cloned();
        }
        let all: Vec<_> = self.either.iter().map(|p| (p.prop(name), p)).collect();
        if all.iter().all(|(value, _)| value.is_none()) {
            return None;
        }
        all.into_iter()
            .map(|(value, part)| match value {
                Some(value) => value,
                None if part.is_open() || part.has_getter(name) => Arg::unknown(),
                None => Arg::new(Val::Undefined),
            })
            .reduce(Arg::join)
    }
    /// Property names in the order of enumeration.
    pub fn names(&self) -> Vec<Rc<str>> {
        let mut out = self.order.borrow().clone();
        if !self.either.is_empty() {
            let mut seen = HashSet::new();
            let all = self.either.iter().flat_map(|p| p.names());
            out.extend(all.filter(|name| seen.insert(name.clone())));
        }
        let index = |name: &str| {
            let number = name.parse::<u32>().ok()?;
            (number.to_string() == name).then_some(number)
        };
        out.sort_by_cached_key(|name| index(name).map_or((1, 0), |n| (0, n)));
        out
    }
    /// Data properties in the order of enumeration.
    pub fn entries(&self) -> Vec<(Rc<str>, Arg<'a>)> {
        let names = self.names().into_iter();
        names
            .filter_map(|name| self.prop(&name).map(|value| (name, value)))
            .collect()
    }
    fn accessors(&self, name: &str, set: bool, out: &mut Vec<Rc<Closure<'a>>>) {
        let table = if set { &self.setters } else { &self.getters };
        out.extend(table.borrow().get(name).cloned());
        for part in &self.either {
            part.accessors(name, set, out);
        }
    }
    pub fn getters(&self, name: &str) -> Vec<Rc<Closure<'a>>> {
        let mut out = vec![];
        self.accessors(name, false, &mut out);
        out
    }
    pub fn setters(&self, name: &str) -> Vec<Rc<Closure<'a>>> {
        let mut out = vec![];
        self.accessors(name, true, &mut out);
        out
    }
    pub fn has_getter(&self, name: &str) -> bool {
        !self.getters(name).is_empty()
    }
    pub fn has_accessor(&self, name: &str) -> bool {
        self.getters.borrow().contains_key(name) || self.setters.borrow().contains_key(name)
    }
    pub fn any_getter(&self) -> Vec<Rc<Closure<'a>>> {
        let names = self.names().into_iter();
        names.flat_map(|name| self.getters(&name)).collect()
    }
    pub fn any_setter(&self) -> Vec<Rc<Closure<'a>>> {
        let names = self.names().into_iter();
        names.flat_map(|name| self.setters(&name)).collect()
    }
    fn listed(&self, name: &Rc<str>) {
        if !self.props.borrow().contains_key(name) && !self.has_accessor(name) {
            self.order.borrow_mut().push(name.clone());
        }
    }
    /// Define a property of a new object. It replaces an accessor.
    pub fn put(&self, name: Rc<str>, value: Arg<'a>) {
        if self.blind {
            return;
        }
        self.listed(&name);
        self.getters.borrow_mut().remove(&name);
        self.setters.borrow_mut().remove(&name);
        self.props.borrow_mut().insert(name, value);
    }
    /// Write a data property. `certain` tells that no way to the code that
    /// follows avoids the write. One of several objects only may have it.
    pub fn write(&self, name: Rc<str>, value: Arg<'a>, certain: bool) {
        for part in &self.either {
            part.write(name.clone(), value.clone(), false);
        }
        if self.blind || !self.either.is_empty() {
            return;
        }
        // An accessor is not replaced. Without a setter it ignores the write.
        if self.has_accessor(&name) {
            if self.props.borrow().contains_key(&name) {
                self.compete(&name, value);
            }
            return;
        }
        if !certain {
            self.doubted.borrow_mut().insert(name.clone());
        }
        let settled = certain && !self.doubted.borrow().contains(&name);
        let next = match self.prop(&name) {
            old if settled && (old.is_none() || !self.is_open()) => value,
            Some(old) => old.join(value),
            None if self.is_open() => Arg::unknown().join(value),
            None => Arg::new(Val::Undefined).join(value),
        };
        self.put(name, next);
    }
    pub fn remove(&self, name: &str, certain: bool) {
        self.either.iter().for_each(|p| p.remove(name, false));
        self.doubted.borrow_mut().insert(name.into());
        if self.has_accessor(name) {
            match certain {
                true => self.put(name.into(), Arg::new(Val::Undefined)),
                false => self.loosen(name),
            }
        } else if let (Some(old), true) = (self.prop(name), self.either.is_empty()) {
            let none = Arg::new(Val::Undefined);
            let next = if certain { none } else { old.join(none) };
            self.put(name.into(), next);
        }
    }
    /// Nothing is known of the property any more.
    pub fn forget(&self, name: &str) {
        self.props.borrow_mut().remove(name);
        self.order.borrow_mut().retain(|n| &**n != name);
    }
    /// Something may have taken the place of an accessor.
    pub fn loosen(&self, name: &str) {
        self.loose.borrow_mut().insert(name.into());
    }
    /// The property holds this value or still has its accessor.
    pub fn compete(&self, name: &Rc<str>, value: Arg<'a>) {
        self.loosen(name);
        let mut props = self.props.borrow_mut();
        let value = match props.remove(name) {
            Some(old) => old.join(value),
            None if self.getters.borrow().contains_key(name) => value,
            // A setter alone reads as undefined.
            None => Arg::new(Val::Undefined).join(value),
        };
        props.insert(name.clone(), value);
    }
    pub fn accessor(&self, name: Rc<str>, set: bool, code: Rc<Closure<'a>>) {
        self.listed(&name);
        let other = if set { &self.getters } else { &self.setters };
        if !other.borrow().contains_key(&name) {
            self.loose.borrow_mut().remove(&name);
        }
        self.props.borrow_mut().remove(&name);
        let table = if set { &self.setters } else { &self.getters };
        table.borrow_mut().insert(name, code);
    }
    /// Something with these sources went into an unknown part of the object.
    pub fn mix(&self, sources: impl IntoIterator<Item = String> + Clone) {
        self.either.iter().for_each(|p| p.mix(sources.clone()));
        self.mixed.borrow_mut().extend(sources);
    }
    /// Go through everything that the object holds.
    pub fn contents(
        &self,
        out: &mut BTreeSet<String>,
        run: &mut dyn FnMut(&Arg<'a>, &mut BTreeSet<String>),
    ) {
        out.extend(self.mixed.borrow().iter().cloned());
        self.props.borrow().values().for_each(|v| run(v, out));
        self.either.iter().for_each(|p| p.contents(out, run));
    }
    /// Other code or an unknown key may have changed every property.
    pub fn blur(&self) {
        self.open.set(true);
        self.either.iter().for_each(|p| p.blur());
        // A property can lead back to this object.
        let mut props = self.props.take();
        for value in props.values_mut() {
            *value = std::mem::replace(value, Arg::unknown()).join(Arg::unknown());
        }
        self.props.replace(props);
        let mut loose = self.loose.borrow_mut();
        loose.extend(self.getters.borrow().keys().cloned());
        loose.extend(self.setters.borrow().keys().cloned());
    }
}
