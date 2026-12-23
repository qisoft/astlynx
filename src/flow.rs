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
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
};

mod assigns;
mod builtin;
mod calls;
mod candidates;
pub(crate) mod card;
mod carry;
mod control;
mod copies;
mod either;
mod enter;
mod expr;
mod items;
mod library;
mod lists;
mod locks;
mod loops;
mod members;
mod memory;
mod names;
mod promise;
mod request;
mod resolve;
mod shape;
mod source;
pub(crate) mod state;
mod summary;
mod texts;
mod types;
mod unit;
mod value;
mod walk;
use control::{Exit, Label, Path};
pub(crate) use shape::{Lock, Point, Shape};
pub(crate) use summary::label;
pub(crate) use unit::{Pool, Unit, Units};
pub(crate) use value::*;

const MAX_DEPTH: usize = 8;
const MAX_FRAMES: usize = 256;
/// Numbers for decisions. Each new one adds to the last.
const MAX_ACTIVATIONS: usize = usize::MAX / 4;
const MAX_STEPS: usize = 512;
const MAX_GUARDS: usize = 6;
/// Nonlocal values that one card lists.
const MAX_INPUTS: usize = 64;
/// Nested expressions and statements over all active calls.
const MAX_NEST: usize = 160;
/// Expressions evaluated for one card, repeated evaluations included.
const MAX_WORK: usize = 200_000;
/// Longest text that constant folding keeps.
const MAX_TEXT: usize = 4_096;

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
impl Def<'_> {
    /// The code can do something with what it is given.
    fn takes_arguments(&self) -> bool {
        let params = self.call.params();
        let used = |p: &FormalParameter| {
            let id = p.pattern.get_binding_identifier();
            id.and_then(|id| id.symbol_id.get()).is_none_or(|id| {
                let mut uses = self.unit.sem.scoping().get_resolved_references(id);
                uses.next().is_some()
            })
        };
        let all = !self.call.arrow() && self.unit.slice(self.call.span()).contains("arguments");
        all || params.rest.is_some() || params.items.iter().any(used)
    }
}

pub(crate) struct ClassRef<'a> {
    pub unit: Rc<Unit<'a>>,
    pub name: String,
    pub class: &'a Class<'a>,
    /// Bindings around a class that a walked function declares.
    pub scope: Option<Rc<Frame<'a>>>,
}

pub(crate) struct Frame<'a> {
    /// Number of the activation. Zero outside of the walked code.
    id: usize,
    unit: Rc<Unit<'a>>,
    parent: Option<Rc<Frame<'a>>>,
    binds: RefCell<HashMap<SymbolId, Arg<'a>>>,
    this: Option<Arg<'a>>,
    /// Returned values and what decided about each return.
    returns: RefCell<Vec<(Arg<'a>, BTreeSet<String>)>>,
    active: Cell<bool>,
    /// Its result is a promise, which takes over what it returns.
    promises: Cell<bool>,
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

/// What a promise does with the failure of a step that belongs to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Carry {
    /// Nobody has taken it yet.
    Open,
    /// A handler or another promise has. Whoever waits again still sees it.
    Taken,
    /// It never leaves the code of the step.
    Inside,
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
    /// Runs after a suspension of the call that contains it.
    pub late: bool,
    /// Runs before a promise settles that the inspected function returns.
    pub returned: bool,
    /// The promises that carry its failure to whoever awaits them.
    pub promises: BTreeMap<String, Carry>,
    /// Groups of steps without a fixed order, with the member it belongs to:
    /// the calls of a promise list, or the rounds of a loop.
    pub groups: Vec<(usize, usize)>,
    /// The round or the later call that it belongs to.
    pub era: usize,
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
    /// Some promise with its failure has no handler.
    fn unhandled(&self) -> bool {
        self.promises.values().any(|c| *c == Carry::Open)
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
    /// The flag marks a static member.
    Member(Rc<ClassRef<'a>>, String, bool),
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

/// What a call goes to: the value, its receiver and the name.
#[derive(Clone)]
struct Target<'a> {
    value: Arg<'a>,
    recv: Option<Arg<'a>>,
    name: String,
    /// The receivers with their functions if there are several.
    each: either::Callees<'a>,
}

/// A function given to other code, when it runs and its steps.
type Handed<'a> = (Rc<Closure<'a>>, &'static str, std::ops::Range<usize>);
type Memo<'a> = HashMap<(String, u32, String), Rc<Outcome<'a>>>;

/// A promise that the code has not waited for yet.
struct Pending {
    /// It has settled as soon as one of these has.
    promises: Vec<String>,
    /// Group of its steps after the first suspension.
    group: usize,
    /// Number of steps when it was stored.
    since: usize,
    /// Number of steps when the code first gave way to it. Nothing of the
    /// group runs before.
    paused: Option<usize>,
}

struct Outcome<'a> {
    steps: Vec<Step>,
    inputs: Vec<Input<'a>>,
    value: Arg<'a>,
    /// Every way through it fails, or none of them ever ends.
    diverges: Option<Fate>,
    /// Activation numbers used by the steps.
    ids: std::ops::Range<usize>,
    /// The memo key compares addresses. Keep what they point to.
    #[allow(dead_code)]
    keep: (Rc<Frame<'a>>, Vec<Arg<'a>>),
    /// Definitions entered on the way.
    visited: Vec<Rc<Def<'a>>>,
    /// The first expression that may throw without a step of its own. Whoever
    /// calls the function cannot tell the others apart from it.
    risk: Option<usize>,
    /// Number of steps that the parameters took. Only the rest of a generator
    /// waits for the iteration.
    begun: usize,
    /// A default value of a parameter may throw, or always does.
    refuses: (bool, Option<Fate>),
    /// Promises and groups of steps that nobody has waited for.
    pending: Vec<(Vec<String>, usize)>,
    /// What it does with promises of the caller, before which of its steps.
    touches: Vec<(usize, carry::Touch)>,
    /// Set while no recorded walk has reached them.
    quiet: Cell<bool>,
}

pub(crate) struct Engine<'a, 'g, 'db> {
    pub units: Units<'a, 'g, 'db>,
    pub steps: Vec<Step>,
    pub inputs: Vec<Input<'a>>,
    /// Definitions entered, in call order. Used to choose source.
    pub visited: Vec<Rc<Def<'a>>>,
    /// What the result of the inspected function depends on, besides its
    /// arguments and constants.
    pub depends: BTreeSet<String>,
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
    handed: Vec<Handed<'a>>,
    stack: Vec<(String, u32)>,
    owner: Vec<String>,
    /// Active functions that called themselves again.
    recursive: HashSet<(String, u32)>,
    frames: usize,
    activations: usize,
    nest: usize,
    work: usize,
    silent: usize,
    /// Receivers of optional links, which run once and before the check.
    gates: Vec<(Rc<Frame<'a>>, Span, Target<'a>)>,
    labels: Vec<Label>,
    /// Where the walk is. The era is zero outside of code that runs again or
    /// later. Inside, other code can have changed what this walk remembers.
    here: Point,
    /// The code around goes on while the walked call is suspended.
    overlaps: bool,
    /// Expressions that may throw without a step of their own, as the number
    /// of steps before each of them.
    risks: Vec<usize>,
    pending: Vec<Pending>,
    touches: Vec<(usize, carry::Touch)>,
    /// Promises that had already settled when the walk got them.
    settled: HashSet<String>,
    /// What went into a storage without a shape of its own, by its identity.
    poured: HashMap<String, BTreeSet<String>>,
    /// Arrays of numbers that may show the memory of another one.
    views: HashMap<String, String>,
    /// Functions that replace members of an object, by its identity.
    replaced: HashMap<(String, String), Arg<'a>>,
    /// Literals of the walk. They can refer to each other.
    shapes: Vec<Rc<Shape<'a>>>,
    /// Classes that derive from a type, by its file and name.
    descendants: HashMap<(String, String), types::Descendants<'a>>,
    /// Other names of an import or an export.
    renamed: Option<HashMap<String, BTreeSet<String>>>,
    /// Classes whose instances are being initialized.
    building: Vec<(String, u32)>,
    /// Exports that are being resolved.
    exporting: HashSet<(String, String)>,
    memo: Memo<'a>,
    /// Grows whenever state that several functions share changes. Earlier
    /// walks saw other values then.
    epoch: usize,
    /// Objects that one release has passed on already.
    releasing: HashSet<*const Shape<'a>>,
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
        for shape in &self.shapes {
            shape.clear();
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
            depends: BTreeSet::new(),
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
            recursive: HashSet::new(),
            frames: 0,
            activations: 0,
            nest: 0,
            work: 0,
            silent: 0,
            gates: vec![],
            labels: vec![],
            here: Point::default(),
            overlaps: false,
            risks: vec![],
            pending: vec![],
            touches: vec![],
            settled: HashSet::new(),
            poured: HashMap::new(),
            views: HashMap::new(),
            replaced: HashMap::new(),
            shapes: vec![],
            descendants: HashMap::new(),
            renamed: None,
            building: vec![],
            exporting: HashSet::new(),
            memo: Memo::new(),
            epoch: 0,
            releasing: HashSet::new(),
            globals: HashMap::new(),
            live: vec![],
        }
    }

    /// Replace the resolution of one call site.
    pub fn resolve_site(&mut self, from: (String, usize, usize), to: (String, usize, usize)) {
        self.overrides.insert(from, to);
    }

    pub fn run(&mut self, code: &Rc<Closure<'a>>) -> Result<()> {
        let def = &code.def;
        let own = def.class.as_ref().map(|c| {
            if members::fixed(c, def.at) {
                return members::class_value(c);
            }
            let kind = Kind::Instance(c.clone(), true, None);
            Arg::object(kind, "this".into(), Home::Receiver)
        });
        let frame = self.enter(def, code.scope.clone(), code.this.clone().or(own));
        self.here.frame = frame.id;
        self.stack.push((def.unit.path.clone(), def.at));
        self.owner.push(def.name.clone());
        self.visited.push(def.clone());
        let cx = Cx::default();
        self.parameters(&frame, def, None, &code.bound, &cx)?;
        let link = self.link(&def.unit, Span::empty(def.at));
        self.contract(&def.name, &cx, link);
        if let Some(body) = def.call.body() {
            self.body(&frame, &def.call, body, &cx)?;
        }
        self.meanwhile(|_| true);
        self.pending.clear();
        summary::settle_late(&mut self.steps);
        self.handed.clear();
        if !self.recursive.is_empty() {
            self.steps.iter_mut().for_each(|s| s.many = true);
        }
        // Closures handed to the caller can still run afterwards.
        let returned = frame.returns.take();
        self.path = Path::default();
        for (value, control) in returned {
            self.depends.extend(value.sources());
            self.depends.extend(control);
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
        let id = self.activation();
        let frame = self.frame(id, &def.unit, scope, this, false);
        let promises = def.call.is_async() && !def.call.generator();
        frame.promises.set(promises);
        frame
    }

    /// Number zero stands for code outside of the walked activations.
    fn frame(
        &mut self,
        id: usize,
        unit: &Rc<Unit<'a>>,
        parent: Option<Rc<Frame<'a>>>,
        this: Option<Arg<'a>>,
        module: bool,
    ) -> Rc<Frame<'a>> {
        let frame = Rc::new(Frame {
            id,
            unit: unit.clone(),
            parent,
            binds: Default::default(),
            this,
            returns: Default::default(),
            active: Cell::new(id > 0),
            promises: Cell::new(false),
            module,
            version: Cell::new(0),
        });
        self.live.push(frame.clone());
        frame
    }

    /// Walk code that runs any number of times, or at another time.
    fn again<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let here = self.here;
        self.here.era = self.activation();
        self.here.region = self.here.era;
        let era = self.here.era;
        let result = run(self);
        let suspended = self.here.era != era;
        self.here = here;
        if suspended {
            self.suspend();
        }
        result
    }

    /// An await or a yield. Other code goes on in the meantime if the call
    /// overlaps with it.
    fn suspend(&mut self) {
        if self.overlaps {
            self.here.era = self.activation();
            self.here.region = self.here.era;
        }
    }

    /// Something here can throw although no step tells so.
    fn risk(&mut self) {
        if !self.path.dead {
            self.risks.push(self.steps.len());
        }
    }

    /// A new object. Every path that sees it has created it.
    fn shape(&mut self) -> Rc<Shape<'a>> {
        let shape = Rc::new(Shape::at(self.here));
        self.shapes.push(shape.clone());
        shape
    }

    /// Items of a container that other code has filled.
    fn items(&mut self) -> Rc<Shape<'a>> {
        let items = self.shape();
        items.publish();
        items
    }

    /// Whether what happens now happens on every way from the creation of the
    /// object to the code that follows.
    fn certain(&self, shape: &Shape, cx: &Cx) -> bool {
        let (here, born) = (self.here, shape.born);
        let own = self.path.sure() || born.frame == here.frame;
        cx.sure && !cx.many && here.region == born.region && own
    }

    /// Define a property and account for the memory of the copy.
    fn define(&mut self, shape: &Shape<'a>, name: Rc<str>, value: Arg<'a>) {
        self.work += 1 + (name.len() + value.weight()) / 256;
        if self.work > MAX_WORK || name.len() > MAX_TEXT {
            self.limited = true;
            shape.blur();
            return;
        }
        shape.put(name, value);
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
        if self.path.dead {
            return None;
        }
        if self.steps.len() >= MAX_STEPS {
            self.limited = true;
            return None;
        }
        let mut guards = cx.guards.clone();
        let mut once = cx.once && !self.path.vague;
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
            late: false,
            returned: false,
            promises: BTreeMap::new(),
            groups: vec![],
            era: self.here.era,
            data: Map::new(),
        });
        self.steps.last_mut()
    }

    fn sure(&self, cx: &Cx) -> bool {
        cx.sure && self.path.sure()
    }

    /// Evaluate without recording. For lazily needed module constants.
    fn quietly<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let steps = std::mem::take(&mut self.steps);
        let inputs = std::mem::take(&mut self.inputs);
        let pruned = std::mem::take(&mut self.pruned);
        let visited = self.visited.len();
        let path = std::mem::take(&mut self.path);
        let handed = std::mem::take(&mut self.handed);
        let risks = std::mem::take(&mut self.risks);
        let pending = std::mem::take(&mut self.pending);
        let touches = std::mem::take(&mut self.touches);
        self.silent += 1;
        let result = work(self);
        self.silent -= 1;
        self.steps = steps;
        self.inputs = inputs;
        self.pruned = pruned;
        self.visited.truncate(visited);
        self.path = path;
        self.handed = handed;
        self.risks = risks;
        self.pending = pending;
        self.touches = touches;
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
                | AstKind::Argument(_)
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
