//! What a name can hold during a walk. Joining two values keeps only what is
//! true for both.
use super::*;

/// Where an object lives relative to the inspected call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Home {
    Local,
    Argument,
    Captured,
    Receiver,
    Module,
    Global,
    Unknown,
}
impl Home {
    pub fn name(self) -> &'static str {
        match self {
            Home::Local => "local",
            Home::Argument => "argument",
            Home::Captured => "captured",
            Home::Receiver => "receiver",
            Home::Module => "module",
            Home::Global => "global",
            Home::Unknown => "unknown",
        }
    }
}

pub(crate) struct Closure<'a> {
    pub def: Rc<Def<'a>>,
    /// Bindings of the activation that created it.
    pub scope: Option<Rc<Frame<'a>>>,
    pub this: Option<Arg<'a>>,
    /// Leading arguments fixed by bind.
    pub bound: Vec<Arg<'a>>,
    /// The receiver comes from bind. No later call can replace it.
    pub fixed: bool,
}
impl<'a> Closure<'a> {
    pub fn new(def: Rc<Def<'a>>, scope: Option<Rc<Frame<'a>>>, this: Option<Arg<'a>>) -> Self {
        Self {
            def,
            scope,
            this,
            bound: vec![],
            fixed: false,
        }
    }
    /// Calling either one does the same with the same bindings.
    pub fn same(self: &Rc<Self>, other: &Rc<Self>) -> bool {
        let alike = |a: &Arg<'a>, b: &Arg<'a>| a.identical(b);
        let scope = match (&self.scope, &other.scope) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let this = match (&self.this, &other.this) {
            (Some(a), Some(b)) => alike(a, b),
            (None, None) => true,
            _ => false,
        };
        Rc::ptr_eq(self, other)
            || (&self.def.unit.path, self.def.at) == (&other.def.unit.path, other.def.at)
                && scope
                && this
                && self.fixed == other.fixed
                && self.bound.len() == other.bound.len()
                && self
                    .bound
                    .iter()
                    .zip(&other.bound)
                    .all(|(a, b)| alike(a, b))
    }
    /// What `this` is in a call. A method that was read from an object and is
    /// called alone has lost it. The class of an instance is still worth a try.
    pub fn receiver(&self, recv: Option<&Arg<'a>>) -> Option<Arg<'a>> {
        let literal = |a: &Arg| matches!(a.val, Val::Object(Kind::Literal(_)));
        let lost = recv.is_none() && !self.fixed && !self.def.call.arrow();
        match &self.this {
            Some(this) if lost && literal(this) => Some(Arg::unknown()),
            Some(this) => Some(this.clone()),
            None => recv.cloned(),
        }
    }
    pub fn given(&self, args: &[Arg<'a>]) -> Vec<Arg<'a>> {
        self.bound.iter().chain(args).cloned().collect()
    }
}

/// Known properties of an object literal, or of one of several literals.
#[derive(Default)]
pub(crate) struct Shape<'a> {
    props: RefCell<HashMap<String, Arg<'a>>>,
    getters: RefCell<HashMap<String, Rc<Closure<'a>>>>,
    setters: RefCell<HashMap<String, Rc<Closure<'a>>>>,
    order: RefCell<Vec<String>>,
    /// Other properties may exist.
    open: Cell<bool>,
    /// Stands for an object that was not found. Nothing is ever known of it.
    blind: bool,
    /// The object is one of these. Its own tables stay empty, so a change
    /// through any name of an object is visible through all of them.
    either: Vec<Rc<Shape<'a>>>,
}
impl<'a> Shape<'a> {
    pub fn unknown() -> Self {
        Self {
            open: Cell::new(true),
            blind: true,
            ..Self::default()
        }
    }
    /// Objects can refer to each other. Nothing else would release them.
    pub fn clear(&self) {
        self.props.take();
        self.getters.take();
        self.setters.take();
    }
    fn one_of(all: [&Rc<Shape<'a>>; 2]) -> Self {
        let mut either: Vec<Rc<Shape<'a>>> = vec![];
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
        }
        Self {
            either,
            ..Self::default()
        }
    }
    /// Other properties than the named ones may exist.
    pub fn is_open(&self) -> bool {
        self.open.get() || self.either.iter().any(|p| p.is_open())
    }
    /// Other code can add properties from now on.
    pub fn publish(&self) {
        self.open.set(true);
        self.either.iter().for_each(|p| p.publish());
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
    pub fn names(&self) -> Vec<String> {
        let mut out = self.order.borrow().clone();
        for part in &self.either {
            for name in part.names() {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        let index = |name: &String| {
            let number = name.parse::<u32>().ok()?;
            (number.to_string() == *name).then_some(number)
        };
        out.sort_by_key(|name| index(name).map_or((1, 0), |n| (0, n)));
        out
    }
    /// Data properties in the order of enumeration.
    pub fn entries(&self) -> Vec<(String, Arg<'a>)> {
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
    pub fn any_getter(&self) -> Vec<Rc<Closure<'a>>> {
        let names = self.names().into_iter();
        names.flat_map(|name| self.getters(&name)).collect()
    }
    fn listed(&self, name: &str) {
        let mut order = self.order.borrow_mut();
        if !order.iter().any(|n| n == name) {
            order.push(name.to_owned());
        }
    }
    /// A definition replaces an accessor. One of several objects only may
    /// have the new value.
    pub fn put(&self, name: &str, value: Arg<'a>) {
        if !self.either.is_empty() {
            for part in &self.either {
                let old = part.prop(name);
                let old = old.unwrap_or_else(|| match part.is_open() {
                    true => Arg::unknown(),
                    false => Arg::new(Val::Undefined),
                });
                part.put(name, old.join(value.clone()));
            }
            return;
        }
        if self.blind {
            return;
        }
        self.getters.borrow_mut().remove(name);
        self.setters.borrow_mut().remove(name);
        self.listed(name);
        self.props.borrow_mut().insert(name.to_owned(), value);
    }
    pub fn accessor(&self, name: &str, set: bool, code: Rc<Closure<'a>>) {
        self.props.borrow_mut().remove(name);
        self.listed(name);
        let table = if set { &self.setters } else { &self.getters };
        table.borrow_mut().insert(name.to_owned(), code);
    }
    /// Other code or an unknown key may have changed every property.
    pub fn blur(&self) {
        self.open.set(true);
        self.either.iter().for_each(|p| p.blur());
        for value in self.props.borrow_mut().values_mut() {
            *value = std::mem::replace(value, Arg::unknown()).join(Arg::unknown());
        }
    }
}

/// Functions that one value may hold.
#[derive(Clone, Default)]
pub(crate) struct Choice<'a> {
    pub functions: Vec<Rc<Closure<'a>>>,
    /// Built-ins by name, such as Math.random.
    pub globals: Vec<String>,
    /// Something else may be there as well.
    pub open: bool,
}

#[derive(Clone)]
pub(crate) enum Kind<'a> {
    Unknown,
    /// A built-in value whose methods are known not to run project code.
    Builtin,
    Array,
    Map,
    Set,
    Promise(Rc<Arg<'a>>),
    /// The flag marks a declared type. A subclass may be behind it.
    Instance(Rc<ClassRef<'a>>, bool),
    /// Declared by a type that only names a shape.
    Interface(Rc<Unit<'a>>, String),
    /// A platform request with its known options.
    Request(Rc<Shape<'a>>),
    Literal(Rc<Shape<'a>>),
    Namespace(String),
    External(String, String),
}

#[derive(Clone)]
pub(crate) enum Val<'a> {
    Unknown,
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(Rc<str>),
    Func(Rc<Closure<'a>>),
    /// Any number of further arguments.
    Rest,
    /// One of several functions. Which one is decided at run time.
    Any(Rc<Choice<'a>>),
    Class(Rc<ClassRef<'a>>),
    Object(Kind<'a>),
}

impl Val<'_> {
    /// A longer text is known to be a text only.
    pub fn text(text: &str) -> Self {
        match text.len() > MAX_TEXT {
            true => Val::Object(Kind::Builtin),
            false => Val::Str(text.into()),
        }
    }
}

/// Implementations or objects behind one value that are followed.
pub(super) const ALTERNATIVES: usize = 6;
/// Functions that one value keeps apart.
const MAX_CHOICES: usize = 16;

/// Marks a source that may or may not differ between calls.
pub(crate) const MAYBE: &str = "unknown stability of ";

#[derive(Clone)]
pub(crate) struct Arg<'a> {
    pub val: Val<'a>,
    /// Identity of the storage behind the value. Empty for plain results.
    pub id: String,
    pub home: Home,
    /// False when several objects may be behind the name.
    pub exact: bool,
    /// Sources that differ between calls and flow into this value.
    pub fresh: BTreeSet<String>,
}
impl<'a> Arg<'a> {
    pub fn new(val: Val<'a>) -> Self {
        Self {
            val,
            id: String::new(),
            home: Home::Local,
            exact: true,
            fresh: BTreeSet::new(),
        }
    }
    pub fn unknown() -> Self {
        Self::new(Val::Unknown)
    }
    pub fn object(kind: Kind<'a>, id: String, home: Home) -> Self {
        Self {
            id,
            home,
            ..Self::new(Val::Object(kind))
        }
    }
    /// Same storage region, unknown shape.
    pub fn part(&self, name: &str) -> Self {
        Self {
            val: Val::Unknown,
            id: if self.id.is_empty() {
                String::new()
            } else {
                format!("{}{name}", self.id)
            },
            ..self.clone()
        }
    }
    pub fn truth(&self) -> Option<bool> {
        Some(match &self.val {
            Val::Undefined | Val::Null => false,
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0 && !n.is_nan(),
            Val::Str(s) => !s.is_empty(),
            Val::Func(_) | Val::Class(_) => true,
            Val::Object(Kind::Request(_)) => true,
            Val::Object(
                Kind::Unknown | Kind::Builtin | Kind::Interface(..) | Kind::External(..),
            ) => return None,
            // A parameter with an object type may still be absent or widened.
            Val::Object(_) if self.home == Home::Local && self.exact => true,
            _ => return None,
        })
    }
    pub fn missing(&self) -> Option<bool> {
        match &self.val {
            Val::Undefined => Some(true),
            Val::Unknown | Val::Any(_) | Val::Rest => None,
            Val::Object(_) if self.home != Home::Local || !self.exact => None,
            _ => Some(false),
        }
    }
    /// The value may be a function that was not found.
    pub fn callable(&self) -> bool {
        matches!(
            self.val,
            Val::Unknown
                | Val::Func(_)
                | Val::Any(_)
                | Val::Rest
                | Val::Object(Kind::Unknown | Kind::Interface(..) | Kind::External(..))
        )
    }
    /// Null or undefined, as optional chains and ?? test it.
    pub fn nullish(&self) -> Option<bool> {
        match &self.val {
            Val::Null => Some(true),
            _ => self.missing(),
        }
    }
    pub fn constant(&self) -> bool {
        matches!(
            self.val,
            Val::Undefined
                | Val::Null
                | Val::Bool(_)
                | Val::Num(_)
                | Val::Str(_)
                | Val::Func(_)
                | Val::Class(_)
        )
    }
    /// No branch, alias or unknown part in the value itself.
    pub fn exact_text(&self) -> bool {
        self.exact || matches!(self.val, Val::Object(Kind::Builtin))
    }
    /// Provably the same value.
    pub fn identical(&self, other: &Self) -> bool {
        match (&self.val, &other.val) {
            (Val::Func(a), Val::Func(b)) => Rc::ptr_eq(a, b),
            (Val::Object(Kind::Literal(a)), Val::Object(Kind::Literal(b))) => Rc::ptr_eq(a, b),
            (Val::Class(a), Val::Class(b)) => {
                a.class.span == b.class.span && a.unit.path == b.unit.path
            }
            _ if self.constant() && other.constant() => self.describe() == other.describe(),
            _ => !self.id.is_empty() && self.id == other.id && self.exact && other.exact,
        }
    }
    /// What a value built from this one depends on. Sources that are merely
    /// not known to be stable carry the mark MAYBE.
    pub fn sources(&self) -> BTreeSet<String> {
        let mut out = self.fresh.clone();
        let open = matches!(
            self.home,
            Home::Captured | Home::Receiver | Home::Module | Home::Global | Home::Unknown
        );
        if open && !self.constant() && out.is_empty() {
            let name = if self.id.is_empty() {
                "a value"
            } else {
                &self.id
            };
            out.insert(format!("{MAYBE}{name}"));
        }
        out
    }
    pub fn describe(&self) -> Option<String> {
        Some(match &self.val {
            Val::Undefined => "undefined".into(),
            Val::Null => "null".into(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => n.to_string(),
            Val::Str(s) => json!(**s).to_string(),
            Val::Func(f) if !f.def.name.is_empty() => format!("function {}", f.def.name),
            _ if !self.id.is_empty() => self.id.clone(),
            _ => return None,
        })
    }
    /// Combine two values of which at least one is a known function, or two
    /// built-in functions with an effect.
    fn choice(&self, other: &Self) -> Option<Choice<'a>> {
        let mut out = Choice::default();
        for a in [self, other] {
            match &a.val {
                Val::Func(c) => out.functions.push(c.clone()),
                Val::Any(c) => {
                    out.functions.extend(c.functions.iter().cloned());
                    out.globals.extend(c.globals.iter().cloned());
                    out.open |= c.open;
                }
                Val::Undefined | Val::Null => {}
                Val::Unknown | Val::Object(Kind::Unknown)
                    if a.home == Home::Global && !a.id.is_empty() =>
                {
                    out.globals.push(a.id.clone());
                }
                _ => out.open = true,
            }
        }
        let acts = |name: &String| {
            builtin::global(name, 1).is_some_and(|kind| !kind.is_empty())
                || builtin::scheduler(name).is_some()
        };
        if out.functions.is_empty() && !out.globals.iter().any(acts) {
            return None;
        }
        let mut functions: Vec<Rc<Closure>> = vec![];
        for c in out.functions {
            if !functions.iter().any(|f| f.same(&c)) {
                functions.push(c);
            }
        }
        out.open |= functions.len() > MAX_CHOICES;
        functions.truncate(MAX_CHOICES);
        out.functions = functions;
        out.globals.sort();
        out.globals.dedup();
        Some(out)
    }
    pub fn join(mut self, other: Self) -> Self {
        self.fresh.extend(other.fresh.iter().cloned());
        let same = match (&self.val, &other.val) {
            (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Num(a), Val::Num(b)) => a == b,
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::Func(a), Val::Func(b)) => a.same(b),
            (Val::Object(Kind::Literal(a)), Val::Object(Kind::Literal(b))) => Rc::ptr_eq(a, b),
            (Val::Object(_), Val::Object(_)) => self.id == other.id && !self.id.is_empty(),
            _ => false,
        };
        if same {
            return self;
        }
        if let Some(choice) = self.choice(&other) {
            return Self {
                val: Val::Any(Rc::new(choice)),
                id: String::new(),
                home: self.home.max(other.home),
                exact: false,
                fresh: self.fresh,
            };
        }
        let absent = |a: &Self| matches!(a.val, Val::Undefined | Val::Null);
        // Either object may be the one, so both have to agree on a property.
        let literal = |a: &Self| match &a.val {
            Val::Object(Kind::Literal(shape)) => Some(shape.clone()),
            _ => None,
        };
        let shapes = match (literal(&self), literal(&other)) {
            (Some(a), Some(b)) => Some((a, b)),
            (Some(a), None) if !absent(&other) => Some((a, Rc::new(Shape::unknown()))),
            (None, Some(b)) if !absent(&self) => Some((b, Rc::new(Shape::unknown()))),
            _ => None,
        };
        let mut kept = if absent(&self) || (other.home > self.home && !absent(&other)) {
            Self {
                fresh: self.fresh,
                ..other
            }
        } else {
            self
        };
        kept.exact = false;
        if let Some((a, b)) = shapes {
            kept.val = Val::Object(Kind::Literal(Rc::new(Shape::one_of([&a, &b]))));
        } else if !matches!(kept.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
            kept.val = Val::Unknown;
        }
        kept
    }
}
