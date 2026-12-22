//! Bounded interpretation of JS/TS bodies for inspect. Walks one definition in
//! evaluation order, follows resolved calls with their argument bindings, and
//! records every step with the call path that led to it. Nothing is executed.
//! Uncertain values widen to unknown, and unknown calls stay visible.
use crate::{graph::Graph, languages, packages, strv};
use anyhow::Result;
use oxc_ast::{ast::*, AstKind};
use oxc_semantic::{NodeId, SymbolId};
use oxc_span::{GetSpan, Span};
use serde_json::{json, Map, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
};

mod builtin;
mod calls;
pub(crate) mod card;
mod enter;
mod expr;
mod library;
mod names;
mod resolve;
mod source;
pub(crate) mod state;
mod summary;
mod types;
mod unit;
mod walk;
pub(crate) use summary::label;
pub(crate) use unit::{Pool, Unit, Units};

const MAX_DEPTH: usize = 8;
const MAX_FRAMES: usize = 256;
const MAX_STEPS: usize = 512;
const MAX_GUARDS: usize = 6;
/// Nested expressions and statements over all active calls.
const MAX_NEST: usize = 160;
/// Expressions evaluated for one card, repeated evaluations included.
const MAX_WORK: usize = 200_000;
/// Longest text that constant folding keeps.
const MAX_TEXT: usize = 4_096;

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

#[derive(Clone)]
pub(crate) enum Callable<'a> {
    Function(&'a Function<'a>),
    Arrow(&'a ArrowFunctionExpression<'a>),
}
impl<'a> Callable<'a> {
    fn params(&self) -> &'a FormalParameters<'a> {
        match self {
            Self::Function(f) => &f.params,
            Self::Arrow(f) => &f.params,
        }
    }
    fn body(&self) -> Option<&'a FunctionBody<'a>> {
        match self {
            Self::Function(f) => f.body.as_deref(),
            Self::Arrow(f) => Some(&f.body),
        }
    }
    fn is_async(&self) -> bool {
        match self {
            Self::Function(f) => f.r#async,
            Self::Arrow(f) => f.r#async,
        }
    }
    fn generator(&self) -> bool {
        matches!(self, Self::Function(f) if f.generator)
    }
    fn arrow(&self) -> bool {
        matches!(self, Self::Arrow(_))
    }
    pub fn span(&self) -> Span {
        match self {
            Self::Function(f) => f.span,
            Self::Arrow(f) => f.span,
        }
    }
}

/// A callable declaration. `at` is the offset of its name, as in graph facts.
pub(crate) struct Def<'a> {
    pub unit: Rc<Unit<'a>>,
    pub name: String,
    pub at: u32,
    /// Declaration text, including the binding or the method head.
    pub span: Span,
    pub call: Callable<'a>,
    pub class: Option<Rc<ClassRef<'a>>>,
}

pub(crate) struct ClassRef<'a> {
    pub unit: Rc<Unit<'a>>,
    pub name: String,
    pub class: &'a Class<'a>,
}

pub(crate) struct Closure<'a> {
    pub def: Rc<Def<'a>>,
    /// Bindings of the activation that created it.
    scope: Option<Rc<Frame<'a>>>,
    this: Option<Arg<'a>>,
    /// Leading arguments fixed by bind.
    bound: Vec<Arg<'a>>,
}
impl<'a> Closure<'a> {
    fn new(def: Rc<Def<'a>>, scope: Option<Rc<Frame<'a>>>, this: Option<Arg<'a>>) -> Self {
        Self {
            def,
            scope,
            this,
            bound: vec![],
        }
    }
    fn given(&self, args: &[Arg<'a>]) -> Vec<Arg<'a>> {
        self.bound.iter().chain(args).cloned().collect()
    }
}

pub(crate) struct Frame<'a> {
    /// Number of the activation. Zero outside of the walked code.
    id: usize,
    unit: Rc<Unit<'a>>,
    parent: Option<Rc<Frame<'a>>>,
    binds: RefCell<HashMap<SymbolId, Arg<'a>>>,
    this: Option<Arg<'a>>,
    returns: RefCell<Vec<Arg<'a>>>,
    active: Cell<bool>,
    module: bool,
    /// Grows with every change of a binding.
    version: Cell<u32>,
}
impl<'a> Frame<'a> {
    fn set(&self, id: SymbolId, value: Arg<'a>) {
        self.version.set(self.version.get() + 1);
        self.binds.borrow_mut().insert(id, value);
    }
    fn find(self: &Rc<Self>, id: SymbolId) -> Option<(Rc<Frame<'a>>, Arg<'a>)> {
        let mut at = Some(self.clone());
        while let Some(frame) = at {
            if let Some(arg) = frame.binds.borrow().get(&id) {
                return Some((frame.clone(), arg.clone()));
            }
            at = frame.parent.clone();
        }
        None
    }
}

/// Known properties of an object literal.
#[derive(Default)]
pub(crate) struct Shape<'a> {
    props: RefCell<HashMap<String, Arg<'a>>>,
    getters: RefCell<HashMap<String, Rc<Closure<'a>>>>,
    setters: RefCell<HashMap<String, Rc<Closure<'a>>>>,
    /// Other properties may exist.
    open: Cell<bool>,
}
impl<'a> Shape<'a> {
    fn put(&self, name: &str, value: Arg<'a>) {
        self.getters.borrow_mut().remove(name);
        self.setters.borrow_mut().remove(name);
        self.props.borrow_mut().insert(name.to_owned(), value);
    }
    /// Other code or an unknown key may have changed every property.
    fn blur(&self) {
        self.open.set(true);
        for value in self.props.borrow_mut().values_mut() {
            *value = value.clone().join(Arg::unknown());
        }
    }
}

/// Functions that one value may hold.
#[derive(Clone, Default)]
pub(crate) struct Choice<'a> {
    functions: Vec<Rc<Closure<'a>>>,
    /// Built-ins by name, such as Math.random.
    globals: Vec<String>,
    /// Something else may be there as well.
    open: bool,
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
    Str(String),
    Func(Rc<Closure<'a>>),
    /// Any number of further arguments.
    Rest,
    /// One of several functions. Which one is decided at run time.
    Any(Rc<Choice<'a>>),
    Class(Rc<ClassRef<'a>>),
    Object(Kind<'a>),
}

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
    fn new(val: Val<'a>) -> Self {
        Self {
            val,
            id: String::new(),
            home: Home::Local,
            exact: true,
            fresh: BTreeSet::new(),
        }
    }
    fn unknown() -> Self {
        Self::new(Val::Unknown)
    }
    fn object(kind: Kind<'a>, id: String, home: Home) -> Self {
        Self {
            id,
            home,
            ..Self::new(Val::Object(kind))
        }
    }
    /// Same storage region, unknown shape.
    fn part(&self, name: &str) -> Self {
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
    fn truth(&self) -> Option<bool> {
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
    fn missing(&self) -> Option<bool> {
        match &self.val {
            Val::Undefined => Some(true),
            Val::Unknown | Val::Any(_) | Val::Rest => None,
            Val::Object(_) if self.home != Home::Local || !self.exact => None,
            _ => Some(false),
        }
    }
    /// Null or undefined, as optional chains and ?? test it.
    fn nullish(&self) -> Option<bool> {
        match &self.val {
            Val::Null => Some(true),
            _ => self.missing(),
        }
    }
    fn constant(&self) -> bool {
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
    fn exact_text(&self) -> bool {
        self.exact || matches!(self.val, Val::Object(Kind::Builtin))
    }
    /// What a value built from this one depends on. Sources that are merely
    /// not known to be stable carry the mark MAYBE.
    fn sources(&self) -> BTreeSet<String> {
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
    fn describe(&self) -> Option<String> {
        Some(match &self.val {
            Val::Undefined => "undefined".into(),
            Val::Null => "null".into(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => n.to_string(),
            Val::Str(s) => json!(s).to_string(),
            Val::Func(f) if !f.def.name.is_empty() => format!("function {}", f.def.name),
            _ if !self.id.is_empty() => self.id.clone(),
            _ => return None,
        })
    }
    /// Combine two values of which at least one is a known function.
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
                Val::Unknown if a.home == Home::Global && !a.id.is_empty() => {
                    out.globals.push(a.id.clone());
                }
                _ => out.open = true,
            }
        }
        if out.functions.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        out.functions
            .retain(|c| seen.insert((c.def.unit.path.clone(), c.def.at)));
        out.globals.sort();
        out.globals.dedup();
        Some(out)
    }
    fn join(mut self, other: Self) -> Self {
        self.fresh.extend(other.fresh.iter().cloned());
        let same = match (&self.val, &other.val) {
            (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Num(a), Val::Num(b)) => a == b,
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::Func(a), Val::Func(b)) => Rc::ptr_eq(&a.def, &b.def),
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
        let mut kept = if absent(&self) || (other.home > self.home && !absent(&other)) {
            Self {
                fresh: self.fresh,
                ..other
            }
        } else {
            self
        };
        kept.exact = false;
        if !matches!(kept.val, Val::Object(_) | Val::Func(_) | Val::Any(_)) {
            kept.val = Val::Unknown;
        }
        kept
    }
}

#[derive(Clone)]
pub(crate) struct Link {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub via: String,
    pub owner: String,
    pub bindings: Option<String>,
    pub target: Option<Value>,
}
impl Link {
    pub fn json(&self) -> Value {
        json!({"path":self.path,"line":self.line,"column":self.column})
    }
    pub fn at(&self) -> String {
        format!("{}:{}", self.path, self.line)
    }
}

/// Condition on the way to a step.
#[derive(Clone, PartialEq)]
pub(crate) struct Guard {
    pub text: String,
    /// The decision it belongs to, as activation and source offset. Texts
    /// alone cannot tell two parameters of the same name apart.
    pub at: Option<(usize, u32)>,
    pub branch: usize,
    /// Number of branches. Zero if there may be others.
    pub of: usize,
}
impl Guard {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            at: None,
            branch: 0,
            of: 0,
        }
    }
    /// Both conditions cannot hold in one run of the decision.
    pub fn excludes(&self, other: &Self) -> bool {
        self.at.is_some() && self.at == other.at && self.branch != other.branch
    }
}

#[derive(Clone)]
pub(crate) struct Step {
    pub kind: String,
    pub evidence: &'static str,
    pub reason: String,
    /// Call path. The last link is the site.
    pub chain: Vec<Link>,
    pub guards: Vec<Guard>,
    /// Runs exactly once whenever the inspected function returns normally.
    pub sure: bool,
    /// Runs exactly once whenever its guards hold and the function returns.
    pub once: bool,
    pub many: bool,
    pub caught: bool,
    pub timing: Option<&'static str>,
    pub transaction: Option<String>,
    pub scope: Option<Home>,
    /// Exact callee text and method name of an unresolved call.
    pub callee: Option<(String, String)>,
    pub data: Map<String, Value>,
}
impl Step {
    pub fn site(&self) -> &Link {
        self.chain.last().unwrap()
    }
    pub fn unknown(&self) -> bool {
        self.evidence == "unknown"
    }
    pub fn local(&self) -> bool {
        self.scope == Some(Home::Local)
    }
    /// Bookkeeping steps that are not effects.
    pub fn quiet(&self) -> bool {
        matches!(self.kind.as_str(), "await" | "read")
    }
}

/// Nonlocal value that influences the result.
#[derive(Clone)]
pub(crate) struct Input<'a> {
    pub id: String,
    pub name: String,
    pub home: Home,
    pub site: Link,
    pub source: Source<'a>,
}
#[derive(Clone)]
pub(crate) enum Source<'a> {
    Symbol(Rc<Unit<'a>>, SymbolId),
    Member(Rc<ClassRef<'a>>, String),
    Environment,
}

#[derive(Clone)]
struct Cx {
    guards: Vec<Guard>,
    sure: bool,
    once: bool,
    many: bool,
    caught: bool,
    timing: Option<&'static str>,
    transaction: Option<String>,
}
impl Default for Cx {
    fn default() -> Self {
        Self {
            guards: vec![],
            sure: true,
            once: true,
            many: false,
            caught: false,
            timing: None,
            transaction: None,
        }
    }
}
impl Cx {
    fn guarded(&self, text: impl Into<String>) -> Self {
        let mut next = self.under(Guard::text(text));
        next.once = false;
        next
    }
    fn under(&self, guard: Guard) -> Self {
        let mut next = self.clone();
        next.sure = false;
        next.once &= push(&mut next.guards, &guard);
        next
    }
    fn deferred(&self, timing: &'static str, many: bool) -> Self {
        Self {
            sure: false,
            once: false,
            many: self.many || many,
            // A later callback does not run inside the surrounding try block.
            caught: false,
            timing: self.timing.or(Some(timing)),
            transaction: None,
            ..self.clone()
        }
    }
    fn repeated(&self, sure: bool) -> Self {
        Self {
            sure: self.sure && sure,
            once: false,
            many: true,
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Exit {
    Return,
    Throw,
    /// Leaves the nearest loop or switch.
    Break,
    /// Leaves the round of a loop, or more than the nearest construct.
    Skip,
}

/// Reachability of the next statement in the current activation.
#[derive(Clone, Default)]
struct Path {
    dead: Option<Exit>,
    returned: bool,
    broken: bool,
    skipped: bool,
    /// Something before may have failed inside a try block with a handler.
    shaky: bool,
    after: Vec<Guard>,
    /// An earlier exit is not covered by `after`.
    vague: bool,
}

/// False if the guard had to be dropped.
fn push(guards: &mut Vec<Guard>, guard: &Guard) -> bool {
    if guard.text.is_empty() {
        return false;
    }
    if guards.contains(guard) {
        return true;
    }
    let room = guards.len() < MAX_GUARDS;
    if room {
        guards.push(guard.clone());
    }
    room
}

/// Definition, timing and the steps of a function given to other code.
type Handed = (String, u32, &'static str, std::ops::Range<usize>);
type Memo<'a> = HashMap<(String, u32, String), Rc<Outcome<'a>>>;

struct Outcome<'a> {
    steps: Vec<Step>,
    inputs: Vec<Input<'a>>,
    value: Arg<'a>,
    diverges: bool,
    /// Activation numbers used by the steps.
    ids: std::ops::Range<usize>,
    /// The memo key compares addresses. Keep what they point to.
    #[allow(dead_code)]
    keep: (Rc<Frame<'a>>, Vec<Arg<'a>>),
    /// Definitions entered on the way.
    visited: Vec<Rc<Def<'a>>>,
    /// Set while no recorded walk has reached them.
    quiet: Cell<bool>,
}

pub(crate) struct Engine<'a, 'g, 'db> {
    pub units: Units<'a, 'g, 'db>,
    pub steps: Vec<Step>,
    pub inputs: Vec<Input<'a>>,
    /// Definitions entered, in call order. Used to choose source.
    pub visited: Vec<Rc<Def<'a>>>,
    /// Branches that known arguments rule out.
    pub pruned: Vec<Value>,
    /// Competing implementations of one call.
    pub candidates: Vec<Value>,
    pub limited: bool,
    /// An overridden call site reached a callable.
    pub overridden: bool,
    pub assumed: usize,
    libraries: packages::Libraries<'g>,
    library: HashMap<(String, String, String), Rc<Vec<Value>>>,
    error: Option<anyhow::Error>,
    overrides: HashMap<(String, usize, usize), (String, usize, usize)>,
    path: Path,
    handed: Vec<Handed>,
    stack: Vec<(String, u32)>,
    owner: Vec<String>,
    frames: usize,
    activations: usize,
    nest: usize,
    work: usize,
    silent: usize,
    /// Receivers of optional calls, which run before the check.
    gates: Vec<(usize, Span, Cx)>,
    /// Classes whose instances are being initialized.
    building: Vec<(String, u32)>,
    /// Exports that are being resolved.
    exporting: HashSet<(String, String)>,
    memo: Memo<'a>,
    globals: HashMap<(String, SymbolId), Arg<'a>>,
    /// Every activation. Closures and their frames refer to each other.
    live: Vec<Rc<Frame<'a>>>,
}

impl Drop for Engine<'_, '_, '_> {
    fn drop(&mut self) {
        for frame in &self.live {
            frame.binds.take();
            frame.returns.take();
        }
    }
}

impl<'a, 'g, 'db> Engine<'a, 'g, 'db> {
    pub fn new(graph: &'g Graph<'db>, pool: &'a Pool) -> Self {
        Self {
            units: Units::new(graph, pool),
            steps: vec![],
            inputs: vec![],
            visited: vec![],
            pruned: vec![],
            candidates: vec![],
            limited: false,
            overridden: false,
            assumed: 0,
            libraries: packages::Libraries::new(
                graph.modules,
                graph.c,
                graph.root,
                &graph.config,
                false,
            ),
            library: HashMap::new(),
            error: None,
            overrides: HashMap::new(),
            path: Path::default(),
            handed: vec![],
            stack: vec![],
            owner: vec![],
            frames: 0,
            activations: 0,
            nest: 0,
            work: 0,
            silent: 0,
            gates: vec![],
            building: vec![],
            exporting: HashSet::new(),
            memo: Memo::new(),
            globals: HashMap::new(),
            live: vec![],
        }
    }

    /// Replace the resolution of one call site.
    pub fn resolve_site(&mut self, from: (String, usize, usize), to: (String, usize, usize)) {
        self.overrides.insert(from, to);
    }

    pub fn run(&mut self, def: &Rc<Def<'a>>, scope: Option<Rc<Frame<'a>>>) -> Result<()> {
        let this = def.class.as_ref().map(|c| {
            Arg::object(
                Kind::Instance(c.clone(), true),
                "this".into(),
                Home::Receiver,
            )
        });
        let frame = self.enter(def, scope, this);
        self.stack.push((def.unit.path.clone(), def.at));
        self.owner.push(def.name.clone());
        self.visited.push(def.clone());
        let cx = Cx::default();
        self.parameters(&frame, def, None, Home::Argument, &cx)?;
        let link = self.link(&def.unit, Span::empty(def.at));
        self.contract(&def.name, &cx, link);
        if let Some(body) = def.call.body() {
            self.body(&frame, &def.call, body, &cx)?;
        }
        // Closures handed to the caller can still run afterwards.
        let returned = frame.returns.take();
        self.path = Path::default();
        for value in returned {
            self.release(&value, "returned_callback", &cx, 0)?;
        }
        frame.active.set(false);
        self.stack.pop();
        self.owner.pop();
        self.limited |= self.units.limited;
        self.error.take().map_or(Ok(()), Err)
    }

    fn enter(
        &mut self,
        def: &Rc<Def<'a>>,
        scope: Option<Rc<Frame<'a>>>,
        this: Option<Arg<'a>>,
    ) -> Rc<Frame<'a>> {
        let this = if def.call.arrow() {
            scope.as_ref().and_then(|s| s.this.clone()).or(this)
        } else {
            this
        };
        let frame = Rc::new(Frame {
            id: self.activation(),
            unit: def.unit.clone(),
            parent: scope,
            binds: Default::default(),
            this,
            returns: Default::default(),
            active: Cell::new(true),
            module: false,
            version: Cell::new(0),
        });
        self.live.push(frame.clone());
        frame
    }

    /// A number that no earlier decision used.
    fn activation(&mut self) -> usize {
        self.activations += 1;
        self.activations
    }

    fn link(&self, unit: &Unit<'a>, span: Span) -> Link {
        let (line, column) = unit.pos(span.start);
        let via: String = unit
            .slice(span)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Link {
            path: unit.path.clone(),
            line,
            column,
            via: via.chars().take(100).collect(),
            owner: self.owner.last().cloned().unwrap_or_default(),
            bindings: None,
            target: None,
        }
    }

    fn emit(
        &mut self,
        cx: &Cx,
        kind: &str,
        evidence: &'static str,
        reason: impl Into<String>,
        link: Link,
    ) -> Option<&mut Step> {
        if self.path.dead.is_some() {
            return None;
        }
        if self.steps.len() >= MAX_STEPS {
            self.limited = true;
            return None;
        }
        let mut guards = cx.guards.clone();
        let mut once = cx.once && !self.path.vague && !self.path.shaky;
        for g in &self.path.after {
            once &= push(&mut guards, g);
        }
        self.steps.push(Step {
            kind: kind.into(),
            evidence,
            reason: reason.into(),
            chain: vec![link],
            guards,
            sure: self.sure(cx),
            once,
            many: cx.many,
            caught: cx.caught,
            timing: cx.timing,
            transaction: cx.transaction.clone(),
            scope: None,
            callee: None,
            data: Map::new(),
        });
        self.steps.last_mut()
    }

    fn sure(&self, cx: &Cx) -> bool {
        cx.sure
            && !self.path.returned
            && !self.path.broken
            && !self.path.skipped
            && !self.path.shaky
    }

    /// Evaluate without recording. For lazily needed module constants.
    fn quietly<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let steps = std::mem::take(&mut self.steps);
        let inputs = std::mem::take(&mut self.inputs);
        let pruned = std::mem::take(&mut self.pruned);
        let visited = self.visited.len();
        let path = std::mem::take(&mut self.path);
        let handed = std::mem::take(&mut self.handed);
        self.silent += 1;
        let result = work(self);
        self.silent -= 1;
        self.steps = steps;
        self.inputs = inputs;
        self.pruned = pruned;
        self.visited.truncate(visited);
        self.path = path;
        self.handed = handed;
        result
    }

    /// A call first evaluated quietly left no trace of the code it reached.
    fn recall(&mut self, known: &Outcome<'a>) {
        if !known.quiet.get() {
            return;
        }
        for def in &known.visited {
            if !self.visited.iter().any(|d| Rc::ptr_eq(d, def)) {
                self.visited.push(def.clone());
            }
        }
        known.quiet.set(self.silent > 0);
    }

    fn contract(&mut self, name: &str, cx: &Cx, link: Link) {
        let graph = self.units.graph;
        if let Some(items) = graph.config["contracts"][name]["effects"].as_array() {
            for kind in items.iter().filter_map(Value::as_str).take(32) {
                self.emit(cx, kind, "declared", "function contract", link.clone());
            }
        }
    }

    /// Record which installed files supplied evidence.
    pub fn libraries_used(&mut self, v: &mut Value) -> Result<()> {
        if self.library.is_empty() {
            return Ok(());
        }
        let graph = self.units.graph;
        let next =
            packages::Libraries::new(graph.modules, graph.c, graph.root, &graph.config, false);
        std::mem::replace(&mut self.libraries, next).attach(v)
    }

    fn effects(&self, unit: &Unit<'a>) -> Option<&'g languages::Effects> {
        languages::for_path(self.units.graph.modules, &unit.path).map(|m| &m.package.effects)
    }
}

pub(crate) fn compact(text: &str, limit: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= limit {
        one
    } else {
        one.chars().take(limit - 1).chain(['…']).collect()
    }
}

/// Climb out of wrappers that do not change the value.
pub(crate) fn unwrap_parent<'a>(unit: &Unit<'a>, mut node: NodeId) -> (NodeId, AstKind<'a>) {
    let nodes = unit.sem.nodes();
    loop {
        let parent = nodes.parent_id(node);
        let kind = nodes.kind(parent);
        if !matches!(
            kind,
            AstKind::ParenthesizedExpression(_)
                | AstKind::TSAsExpression(_)
                | AstKind::TSNonNullExpression(_)
                | AstKind::TSSatisfiesExpression(_)
                | AstKind::TSTypeAssertion(_)
                | AstKind::ChainExpression(_)
        ) {
            return (parent, kind);
        }
        node = parent;
    }
}
