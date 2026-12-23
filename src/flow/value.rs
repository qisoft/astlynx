//! What a name can hold during a walk. Joining two values keeps only what is
//! true for both.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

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

/// Whether the receiver of a function is set for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bind {
    Free,
    /// The class or other code may have bound it.
    Maybe,
    /// The receiver comes from bind. No later call can replace it.
    Fixed,
}

pub(crate) struct Closure<'a> {
    pub def: Rc<Def<'a>>,
    /// Bindings of the activation that created it.
    pub scope: Option<Rc<Frame<'a>>>,
    pub this: Option<Arg<'a>>,
    /// Leading arguments fixed by bind.
    pub bound: Vec<Arg<'a>>,
    pub bind: Bind,
}
impl<'a> Closure<'a> {
    pub fn new(def: Rc<Def<'a>>, scope: Option<Rc<Frame<'a>>>, this: Option<Arg<'a>>) -> Self {
        Self {
            def,
            scope,
            this,
            bound: vec![],
            bind: Bind::Free,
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
                && self.bind == other.bind
                && self.bound.len() == other.bound.len()
                && self
                    .bound
                    .iter()
                    .zip(&other.bound)
                    .all(|(a, b)| alike(a, b))
    }
    /// What `this` is in a call. A method that was read from an object and is
    /// called alone has lost it. Class bodies are strict, so nothing is left.
    pub fn receiver(&self, recv: Option<&Arg<'a>>) -> Option<Arg<'a>> {
        let lost = recv.is_none() && self.bind == Bind::Free && !self.def.call.arrow();
        match &self.this {
            Some(_) if lost && self.def.class.is_some() => Some(Arg::new(Val::Undefined)),
            Some(_) if lost => Some(Arg::unknown()),
            Some(this) => Some(this.clone()),
            None => recv.cloned(),
        }
    }
    /// What `this` can be when other code runs the function. It often gets the
    /// receiver as well, so the class of an instance is still worth a try.
    pub fn handed_receiver(&self) -> Option<Arg<'a>> {
        let literal = |a: &Arg| matches!(a.val, Val::Object(Kind::Literal(_)));
        match &self.this {
            Some(this) if literal(this) => self.receiver(None),
            this => this.clone(),
        }
    }
    /// What `this` is when a caller names a receiver.
    pub fn with(&self, this: Option<Arg<'a>>) -> Option<Arg<'a>> {
        if self.def.call.arrow() {
            return self.this.clone();
        }
        match (self.bind, &self.this) {
            (Bind::Fixed, own) => own.clone(),
            (Bind::Maybe, Some(own)) => {
                Some(own.clone().join(this.unwrap_or(Arg::new(Val::Undefined))))
            }
            _ => this,
        }
    }
    pub fn given(&self, args: &[Arg<'a>]) -> Vec<Arg<'a>> {
        self.bound.iter().chain(args).cloned().collect()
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

/// How a promise settles, as far as it is certain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    Open,
    Fulfills,
    Rejects,
    Never,
}
impl Fate {
    pub fn join(self, other: Self) -> Self {
        match self == other {
            true => self,
            false => Fate::Open,
        }
    }
    /// Code that can always fail has run before.
    pub fn doubted(self) -> Self {
        match self {
            Fate::Fulfills => Fate::Open,
            other => other,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Kind<'a> {
    Unknown,
    /// A built-in value whose methods are known not to run project code.
    Builtin,
    /// Containers with their known items, by position.
    Array(Rc<Shape<'a>>),
    Map(Rc<Shape<'a>>),
    Set(Rc<Shape<'a>>),
    /// The value it fulfills with, or the reason if it certainly rejects.
    Promise(Rc<Arg<'a>>, Fate),
    /// The flag marks a declared type. A subclass may be behind it. An
    /// instance that the walk has created comes with its fields.
    Instance(Rc<ClassRef<'a>>, bool, Option<Rc<Shape<'a>>>),
    /// Declared by a type that only names a shape.
    Interface(Rc<Unit<'a>>, String),
    /// Settles a promise that this code creates. The flag tells to reject it.
    Settle(Rc<Shape<'a>>, bool),
    /// A platform request with its known options.
    Request(Rc<Shape<'a>>),
    /// Its headers, by their names in lower case.
    Headers(Rc<Shape<'a>>),
    Literal(Rc<Shape<'a>>),
    Namespace(String),
    External(String, String),
    /// One of several objects of different kinds.
    Either(Rc<Vec<Arg<'a>>>),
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

impl<'a> Kind<'a> {
    /// The items of a container.
    pub fn items(&self) -> Option<&Rc<Shape<'a>>> {
        match self {
            Kind::Array(items) | Kind::Map(items) | Kind::Set(items) => Some(items),
            _ => None,
        }
    }
    /// Properties or items that several names can share.
    fn shared(&self) -> Option<&Rc<Shape<'a>>> {
        match self {
            Kind::Literal(shape) | Kind::Headers(shape) => Some(shape),
            _ => self.items(),
        }
    }
    /// The same kind of object with these properties or items.
    pub fn with(&self, shape: Rc<Shape<'a>>) -> Self {
        match self {
            Kind::Instance(class, open, Some(_)) => {
                Kind::Instance(class.clone(), *open, Some(shape))
            }
            Kind::Array(_) => Kind::Array(shape),
            Kind::Map(_) => Kind::Map(shape),
            Kind::Set(_) => Kind::Set(shape),
            Kind::Headers(_) => Kind::Headers(shape),
            _ => Kind::Literal(shape),
        }
    }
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
/// Longest identity of a storage. Every copy of a value has its own.
const MAX_ID: usize = 400;
/// Contents that decide what an object depends on.
const MAX_CONTENTS: usize = 1_000;

/// Marks a source that may or may not differ between calls.
pub(crate) const MAYBE: &str = "unknown stability of ";

/// An identity of limited length. Different long names stay different.
fn identity(id: String) -> String {
    if id.len() <= MAX_ID {
        return id;
    }
    let mut hash = DefaultHasher::new();
    id.hash(&mut hash);
    let end = (0..MAX_ID - 40).rev().find(|i| id.is_char_boundary(*i));
    format!("{}…{:016x}", &id[..end.unwrap_or(0)], hash.finish())
}

#[derive(Clone)]
pub(crate) struct Arg<'a> {
    pub val: Val<'a>,
    /// Identity of the storage behind the value. Empty for plain results.
    pub id: String,
    pub home: Home,
    /// False when several objects may be behind the name.
    pub exact: bool,
    /// A declared type or a check tells that it is neither null nor undefined.
    pub present: bool,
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
            present: false,
            fresh: BTreeSet::new(),
        }
    }
    /// Nothing is known, not even whether the next call gets the same.
    pub fn unknown() -> Self {
        Self {
            fresh: BTreeSet::from([format!("{MAYBE}a value")]),
            ..Self::new(Val::Unknown)
        }
    }
    pub fn object(kind: Kind<'a>, id: String, home: Home) -> Self {
        Self {
            id: identity(id),
            home,
            ..Self::new(Val::Object(kind))
        }
    }
    /// A value of which only the storage is known.
    pub fn stored(id: String, home: Home) -> Self {
        Self {
            id: identity(id),
            home,
            ..Self::new(Val::Unknown)
        }
    }
    /// The same functions with these leading arguments.
    pub fn given(&self, args: &[Self]) -> Self {
        let bound = |c: &Rc<Closure<'a>>| {
            let mut next = Closure::new(c.def.clone(), c.scope.clone(), c.this.clone());
            (next.bind, next.bound) = (c.bind, c.given(args));
            Rc::new(next)
        };
        let val = match &self.val {
            Val::Func(c) if !args.is_empty() => Val::Func(bound(c)),
            Val::Any(all) if !args.is_empty() => Val::Any(Rc::new(Choice {
                functions: all.functions.iter().map(bound).collect(),
                ..(**all).clone()
            })),
            other => other.clone(),
        };
        Self {
            val,
            ..self.clone()
        }
    }
    /// The objects that the value may be.
    pub fn either(&self) -> Option<Rc<Vec<Self>>> {
        match &self.val {
            Val::Object(Kind::Either(all)) => Some(all.clone()),
            _ => None,
        }
    }
    /// What decides which of several objects the value is. A source that their
    /// contents have as well may belong to these alone.
    pub fn choosing(&self) -> BTreeSet<String> {
        let mut own = BTreeSet::new();
        if self.fresh.is_empty() {
            return own;
        }
        match self.either() {
            Some(all) => all.iter().for_each(|part| own.extend(part.sources())),
            None => {
                let bare = Self {
                    fresh: BTreeSet::new(),
                    ..self.clone()
                };
                own.extend(bare.sources());
            }
        }
        let sources = self
            .fresh
            .iter()
            .map(|s| match own.contains(s) && !s.starts_with(MAYBE) {
                true => format!("{MAYBE}{s}"),
                false => s.clone(),
            });
        sources.collect()
    }
    /// Same storage region, unknown shape.
    pub fn part(&self, name: &str) -> Self {
        Self {
            val: Val::Unknown,
            id: if self.id.is_empty() {
                String::new()
            } else {
                identity(format!("{}{name}", self.id))
            },
            ..self.clone()
        }
    }
    pub fn items(&self) -> Option<&Rc<Shape<'a>>> {
        match &self.val {
            Val::Object(kind) => kind.items(),
            _ => None,
        }
    }
    /// Properties or items that several names can share.
    pub fn shared(&self) -> Option<&Rc<Shape<'a>>> {
        match &self.val {
            Val::Object(kind) => kind.shared(),
            _ => None,
        }
    }
    /// Everything that the walk remembers of the object.
    pub fn state(&self) -> Option<&Rc<Shape<'a>>> {
        match &self.val {
            Val::Object(Kind::Instance(_, _, fields)) => fields.as_ref(),
            _ => self.shared(),
        }
    }
    /// How an await of the value ends.
    pub fn fate(&self) -> Fate {
        match &self.val {
            Val::Object(Kind::Promise(_, fate)) => *fate,
            Val::Object(Kind::Array(_) | Kind::Map(_) | Kind::Set(_)) => Fate::Fulfills,
            _ if self.constant() => Fate::Fulfills,
            _ => Fate::Open,
        }
    }
    /// Reading a property of it can throw.
    pub fn doubtful(&self) -> bool {
        let open = match &self.val {
            Val::Unknown | Val::Rest | Val::Object(Kind::Unknown) => true,
            Val::Object(Kind::Literal(_)) => !self.exact,
            Val::Object(Kind::Either(all)) => all.iter().any(Self::doubtful),
            _ => false,
        };
        let own = matches!(self.home, Home::Local | Home::Argument | Home::Unknown);
        open && own && !self.present && self.nullish().is_none()
    }
    /// Size of its texts. Copies of a value have their own.
    pub fn weight(&self) -> usize {
        self.id.len() + self.fresh.iter().map(String::len).sum::<usize>()
    }
    pub fn truth(&self) -> Option<bool> {
        Some(match &self.val {
            Val::Undefined | Val::Null => false,
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0 && !n.is_nan(),
            Val::Str(s) => !s.is_empty(),
            Val::Func(_) | Val::Class(_) => true,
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
        if let Some(all) = self.either() {
            return all.iter().any(Self::callable);
        }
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
    /// The kind of the object decides which code its members have.
    fn dispatches(&self) -> bool {
        matches!(
            self.val,
            Val::Object(
                Kind::Instance(..)
                    | Kind::Interface(..)
                    | Kind::External(..)
                    | Kind::Namespace(_)
                    | Kind::Request(_)
                    | Kind::Settle(..)
                    | Kind::Either(_)
            )
        )
    }
    /// The value is one of both objects.
    fn one_of(self, other: Self, present: bool) -> Self {
        let mut parts: Vec<Self> = vec![];
        let home = self.home.max(other.home);
        let fresh = self.fresh.clone();
        for a in [self, other] {
            let all = a
                .either()
                .map_or_else(|| vec![a.clone()], |all| all.to_vec());
            for part in all {
                let known = parts.iter_mut().find(|p| p.alike(&part));
                match known {
                    Some(known) => {
                        // The same code. The object itself is another one.
                        known.exact &= known.id == part.id && part.exact;
                        if known.home < part.home {
                            (known.id, known.home) = (part.id, part.home);
                        }
                        known.fresh.extend(part.fresh);
                        known.present &= part.present;
                    }
                    None => parts.push(part),
                }
            }
        }
        if parts.len() == 1 {
            let mut only = parts.pop().unwrap();
            (only.exact, only.present) = (false, present);
            only.fresh.extend(fresh);
            return only;
        }
        let rest = parts.iter().any(|p| matches!(p.val, Val::Rest));
        if rest || parts.len() > ALTERNATIVES {
            // Whoever uses the value reports that more of them exist.
            parts.retain(|p| !matches!(p.val, Val::Rest));
            parts.truncate(ALTERNATIVES);
            parts.push(Self {
                val: Val::Rest,
                ..Self::unknown()
            });
        }
        let val = Val::Object(Kind::Either(Rc::new(parts)));
        Self {
            exact: false,
            home,
            present,
            fresh,
            ..Self::new(val)
        }
    }
    /// Members of both have the same code.
    fn alike(&self, other: &Self) -> bool {
        match (&self.val, &other.val) {
            (Val::Object(Kind::Instance(_, _, a)), Val::Object(Kind::Instance(_, _, b))) => {
                let same = match (a, b) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                    (None, None) => self.id == other.id && self.home == other.home,
                    _ => false,
                };
                same && self.same_class(other)
            }
            (Val::Object(Kind::Interface(a, x)), Val::Object(Kind::Interface(b, y))) => {
                a.path == b.path && x == y
            }
            (Val::Object(Kind::External(a, x)), Val::Object(Kind::External(b, y))) => {
                a == b && x == y
            }
            (Val::Object(Kind::Namespace(a)), Val::Object(Kind::Namespace(b))) => a == b,
            (Val::Unknown, Val::Unknown) => self.id == other.id && self.home == other.home,
            (Val::Rest, Val::Rest) => true,
            _ => self.identical(other),
        }
    }
    /// Both are instances of one class.
    pub fn same_class(&self, other: &Self) -> bool {
        match (&self.val, &other.val) {
            (Val::Object(Kind::Instance(a, x, _)), Val::Object(Kind::Instance(b, y, _))) => {
                a.class.span == b.class.span && a.unit.path == b.unit.path && x == y
            }
            _ => false,
        }
    }
    /// Joining the other value would add nothing.
    pub fn covers(&self, other: &Self) -> bool {
        let known = |all: &Choice<'a>, c: &Rc<Closure<'a>>| all.functions.iter().any(|f| f.same(c));
        let same = match (&self.val, &other.val) {
            (Val::Any(all), Val::Func(c)) => known(all, c),
            (Val::Any(all), Val::Any(more)) => {
                more.functions.iter().all(|c| known(all, c))
                    && more.globals.iter().all(|name| all.globals.contains(name))
                    && all.open >= more.open
            }
            (
                Val::Object(Kind::Builtin),
                Val::Object(Kind::Builtin) | Val::Bool(_) | Val::Num(_) | Val::Str(_),
            ) => true,
            (Val::Unknown, Val::Unknown | Val::Object(Kind::Builtin)) => self.home >= other.home,
            _ => self.identical(other),
        };
        same && other.fresh.is_subset(&self.fresh)
    }
    /// Provably the same value.
    pub fn identical(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.state(), other.state()) {
            return Rc::ptr_eq(a, b);
        }
        match (&self.val, &other.val) {
            (Val::Func(a), Val::Func(b)) => Rc::ptr_eq(a, b),
            (Val::Class(a), Val::Class(b)) => {
                let around = |c: &ClassRef<'a>| c.scope.as_ref().map(Rc::as_ptr);
                a.class.span == b.class.span && a.unit.path == b.unit.path && around(a) == around(b)
            }
            _ if self.constant() && other.constant() => self.describe() == other.describe(),
            _ => !self.id.is_empty() && self.id == other.id && self.exact && other.exact,
        }
    }
    /// What a value built from this one depends on, its contents included.
    /// Sources that are merely not known to be stable carry the mark MAYBE.
    pub fn sources(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.trace(&mut out, &mut HashSet::new(), &mut 0);
        out
    }
    fn trace(
        &self,
        out: &mut BTreeSet<String>,
        seen: &mut HashSet<*const Shape<'a>>,
        count: &mut usize,
    ) {
        *count += 1;
        out.extend(self.fresh.iter().cloned());
        let open = matches!(
            self.home,
            Home::Captured | Home::Receiver | Home::Module | Home::Global | Home::Unknown
        );
        let name = match self.id.is_empty() {
            true => "a value",
            false => &self.id,
        };
        if open {
            // Its contents belong to the same storage.
            if !self.constant() && self.fresh.is_empty() {
                out.insert(format!("{MAYBE}{name}"));
            }
            return;
        }
        match &self.val {
            Val::Object(Kind::Promise(inner, _)) => return inner.trace(out, seen, count),
            Val::Object(Kind::Either(all)) => {
                return all.iter().for_each(|part| part.trace(out, seen, count));
            }
            // The fields of an object of this walk are not followed.
            Val::Unknown | Val::Object(Kind::Unknown | Kind::Instance(..))
                if self.home == Home::Local && !self.id.is_empty() && self.fresh.is_empty() =>
            {
                out.insert(format!("{MAYBE}{name}"));
            }
            _ => {}
        }
        let Some(shape) = self.shared().filter(|s| seen.insert(Rc::as_ptr(s))) else {
            return;
        };
        shape.contents(out, &mut |value, out| {
            if *count < MAX_CONTENTS {
                value.trace(out, seen, count);
            } else {
                out.insert(format!("{MAYBE}{name}"));
            }
        });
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
        let there = |a: &Self| a.present || a.nullish() == Some(false);
        let present = there(&self) && there(&other);
        self.fresh.extend(other.fresh.iter().cloned());
        let same = match (&self.val, &other.val) {
            (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Num(a), Val::Num(b)) => a == b,
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::Func(a), Val::Func(b)) => a.same(b),
            (Val::Object(Kind::Promise(a, x)), Val::Object(Kind::Promise(b, y))) => {
                Rc::ptr_eq(a, b) && x == y && self.id == other.id
            }
            (Val::Object(Kind::Promise(..)), _) | (_, Val::Object(Kind::Promise(..))) => false,
            (Val::Object(_), Val::Object(_)) => match (self.state(), other.state()) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => self.id == other.id && !self.id.is_empty(),
            },
            _ => false,
        };
        if same {
            // One of them may already be one of several values.
            self.exact &= other.exact;
            self.present = present;
            return self;
        }
        let promise = |a: &Self| matches!(a.val, Val::Object(Kind::Promise(..)));
        let waits = promise(&self) || promise(&other);
        if let Some(choice) = self.choice(&other).filter(|_| !waits) {
            return Self {
                val: Val::Any(Rc::new(choice)),
                id: String::new(),
                home: self.home.max(other.home),
                exact: false,
                present,
                fresh: self.fresh,
            };
        }
        // An await treats any other value as a promise that fulfills with it.
        let settled = |a: &Self| match &a.val {
            Val::Object(Kind::Promise(inner, fate)) => ((**inner).clone(), *fate),
            _ => (a.clone(), a.fate()),
        };
        if waits {
            let ((a, x), (b, y)) = (settled(&self), settled(&other));
            let value = match (x == Fate::Rejects, y == Fate::Rejects) {
                (true, false) => b,
                (false, true) => a,
                _ => a.join(b),
            };
            return Self {
                exact: false,
                home: self.home.max(other.home),
                fresh: self.fresh,
                ..Self::new(Val::Object(Kind::Promise(Rc::new(value), x.join(y))))
            };
        }
        let absent = |a: &Self| matches!(a.val, Val::Undefined | Val::Null);
        if !absent(&self) && !absent(&other) && (self.dispatches() || other.dispatches()) {
            return self.one_of(other, present);
        }
        // Either object may be the one, so both have to agree on a property. A
        // list without known items adds nothing to an unknown value.
        let shapes = match (self.shared(), other.shared()) {
            (Some(a), Some(b)) => Some((a.clone(), b.clone())),
            (Some(a), None) if !absent(&other) => Some((a.clone(), Rc::new(Shape::unknown()))),
            (None, Some(b)) if !absent(&self) => Some((b.clone(), Rc::new(Shape::unknown()))),
            _ => None,
        };
        let kind = [&self, &other].into_iter().find_map(|a| match &a.val {
            Val::Object(kind)
                if a.shared()
                    .is_some_and(|s| kind.items().is_none() || s.holds()) =>
            {
                Some(kind.clone())
            }
            _ => None,
        });
        // Both have no code of their own, or nothing tells that they do not.
        let text = |a: &Self| {
            let known = matches!(a.val, Val::Bool(_) | Val::Num(_) | Val::Str(_));
            known || matches!(a.val, Val::Object(Kind::Builtin))
        };
        let plain = text(&self) && text(&other);
        let vague = !absent(&self) && !absent(&other) && text(&self) != text(&other);
        let mut kept = if absent(&self) || (other.home > self.home && !absent(&other)) {
            Self {
                fresh: self.fresh,
                ..other
            }
        } else {
            self
        };
        kept.exact = false;
        kept.present = present;
        let both = shapes.zip(kind.or_else(|| match &kept.val {
            Val::Object(kind) => kind.shared().map(|_| kind.clone()),
            _ => None,
        }));
        if let Some(((a, b), kind)) = both {
            kept.val = Val::Object(kind.with(Rc::new(Shape::one_of([&a, &b]))));
        } else if plain {
            kept.val = Val::Object(Kind::Builtin);
        } else if vague || !matches!(kept.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
            kept.val = Val::Unknown;
        }
        kept
    }
}
