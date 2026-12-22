//! Chooses the source lines of an inspect card.
use super::{state::Uses, *};
use std::collections::BTreeMap;

/// Source budget of one card in bytes, line heads included.
const SOURCE: usize = 7_000;
/// Ceiling for code that is shown in any case.
const CEILING: usize = 16_000;
/// Longer lines are generated or minified.
const WIDTH: usize = 400;
/// Naming the rest of a file costs more than showing so few lines.
const REST: usize = 3;
pub(super) const WHOLE_BODY: usize = 170;
const CALLEE_BODY: usize = 45;
const CLASS_BODY: usize = 80;
/// A longer helper without effects is only named.
const PURE_BODY: usize = 8;
/// Indirect bookkeeping beyond this size is only named.
const BOOKKEEPING: usize = 10;
const USE_BODY: usize = 30;
const WRITER_BODY: usize = 12;
const IMPORTS: usize = 14;
const TYPE_BODY: usize = 20;

struct Piece {
    path: String,
    /// Lines to show, 1-based.
    lines: BTreeSet<usize>,
    role: &'static str,
    name: String,
    /// Set when lines of a longer body are left out.
    total: Option<usize>,
}

/// Include the doc comment and the statement around a declaration.
pub(super) fn extent(unit: &Unit, span: Span) -> (usize, usize) {
    let mut start = span.start;
    let end = span.end;
    for s in unit.statements() {
        if s.start < start && s.end >= end && s.size() < span.size() + 200 {
            start = s.start;
        }
    }
    let mut first = unit.line(start);
    let last = unit.line(end.saturating_sub(1).max(start));
    if let Some(c) = unit
        .sem
        .comments()
        .iter()
        .rev()
        .find(|c| c.span.end <= start)
    {
        let gap = &unit.text[c.span.end as usize..start as usize];
        if gap.trim().is_empty() && gap.matches('\n').count() <= 1 {
            let from = unit.line(c.span.start);
            // A long comment is documentation, not evidence.
            if first - from <= 8 {
                first = from;
            }
        }
    }
    (first, last)
}

/// Lines of a long body that decide what it does.
fn critical(unit: &Unit, def: &Def, steps: &[Step]) -> BTreeSet<usize> {
    let span = def.span;
    let mut out = BTreeSet::new();
    let (first, last) = extent(unit, span);
    let head = def.call.body().map_or(first, |b| unit.line(b.span.start));
    out.extend(first..=head.min(first + 12));
    out.insert(last);
    for step in steps {
        for link in &step.chain {
            if link.path == unit.path && (first..=last).contains(&link.line) {
                out.insert(link.line);
            }
        }
    }
    for n in unit.sem.nodes().iter() {
        let s = n.kind().span();
        if s.start < span.start || s.end > span.end {
            continue;
        }
        let from = unit.line(s.start);
        match n.kind() {
            AstKind::IfStatement(i) => {
                out.extend(from..=unit.line(i.test.span().end).min(from + 3))
            }
            AstKind::ReturnStatement(_) | AstKind::ThrowStatement(_) => {
                out.extend(from..=unit.line(s.end - 1).min(from + 2))
            }
            AstKind::ForStatement(_)
            | AstKind::ForOfStatement(_)
            | AstKind::ForInStatement(_)
            | AstKind::WhileStatement(_)
            | AstKind::SwitchStatement(_)
            | AstKind::SwitchCase(_)
            | AstKind::CatchClause(_)
            | AstKind::AwaitExpression(_)
            | AstKind::AssignmentExpression(_) => {
                out.insert(from);
            }
            _ => {}
        }
    }
    close_gaps(&mut out, 2);
    out
}

/// Showing a line costs less than marking its absence.
fn close_gaps(lines: &mut BTreeSet<usize>, gap: usize) {
    let all: Vec<_> = lines.iter().copied().collect();
    for w in all.windows(2) {
        if w[1] - w[0] <= gap + 1 {
            lines.extend(w[0]..w[1]);
        }
    }
}

pub(super) struct Excerpt<'a> {
    pieces: Vec<Piece>,
    omitted: Vec<String>,
    left: usize,
    /// Bytes of all pieces, also of those that ignore the budget.
    spent: usize,
    units: HashMap<String, Rc<Unit<'a>>>,
}

impl<'a> Excerpt<'a> {
    pub fn new() -> Self {
        Excerpt {
            pieces: vec![],
            omitted: vec![],
            left: SOURCE,
            spent: 0,
            units: HashMap::new(),
        }
    }

    /// Bytes that a line takes in the card.
    fn cost(unit: &Unit, line: usize) -> usize {
        clip(unit.line_text(line)).len() + 7
    }

    pub fn empty(&self) -> bool {
        self.pieces.is_empty()
    }

    fn omit(&mut self, name: &str) {
        if !self.omitted.iter().any(|n| n == name) {
            self.omitted.push(name.to_owned());
        }
    }

    fn shown(&self, path: &str, line: usize) -> bool {
        self.pieces
            .iter()
            .any(|p| p.path == path && p.lines.contains(&line))
    }

    pub fn add(
        &mut self,
        unit: &Rc<Unit<'a>>,
        mut lines: BTreeSet<usize>,
        role: &'static str,
        name: &str,
        total: Option<usize>,
        force: bool,
    ) -> bool {
        lines.retain(|&l| !self.shown(&unit.path, l));
        if lines.is_empty() {
            return true;
        }
        let mut total = total;
        let mut cost: usize = 40 + lines.iter().map(|&l| Self::cost(unit, l)).sum::<usize>();
        let used = self.spent;
        if force && used + cost > CEILING {
            // Keep the beginning. The rest is marked as missing.
            let mut room = CEILING.saturating_sub(used + 40);
            let count = lines.len();
            lines = lines
                .into_iter()
                .take_while(|&l| {
                    let next = room.checked_sub(Self::cost(unit, l));
                    room = next.unwrap_or(0);
                    next.is_some()
                })
                .collect();
            total = total.or(Some(count));
            cost = CEILING.saturating_sub(used);
            if lines.is_empty() {
                self.omitted.push(name.to_owned());
                return false;
            }
        }
        if cost > self.left && !force {
            self.omit(name);
            return false;
        }
        self.left = self.left.saturating_sub(cost);
        self.spent += cost;
        self.units.insert(unit.path.clone(), unit.clone());
        self.pieces.push(Piece {
            path: unit.path.clone(),
            lines,
            role,
            name: name.into(),
            total,
        });
        true
    }

    pub fn declaration(
        &mut self,
        unit: &Rc<Unit<'a>>,
        span: Span,
        role: &'static str,
        name: &str,
    ) -> bool {
        let (a, b) = extent(unit, span);
        self.add(unit, (a..=b).collect(), role, name, None, false)
    }

    pub fn json(&self) -> Value {
        // Join pieces of one file so that its header appears once.
        let mut files: Vec<(&str, BTreeSet<usize>, Vec<Value>)> = vec![];
        for p in &self.pieces {
            let mut part = json!({"role":p.role,"name":p.name});
            if let Some(total) = p.total {
                part["body_lines"] = json!(total);
                part["partial"] = json!(true);
            }
            match files.iter_mut().find(|(path, ..)| *path == p.path) {
                Some((_, lines, parts)) => {
                    lines.extend(&p.lines);
                    parts.push(part);
                }
                None => files.push((&p.path, p.lines.clone(), vec![part])),
            }
        }
        let mut room = CEILING.saturating_sub(self.spent);
        let items: Vec<_> = files
            .into_iter()
            .map(|(path, mut lines, parts)| {
                let unit = &self.units[path];
                let shown = lines.clone();
                let count = unit.text.lines().count();
                close_gaps(&mut lines, 1);
                if lines.len() + REST >= count {
                    lines.extend(1..=count);
                }
                lines.retain(|&l| {
                    let cost = if shown.contains(&l) {
                        0
                    } else {
                        Self::cost(unit, l)
                    };
                    let fits = cost <= room;
                    room -= if fits { cost } else { 0 };
                    fits
                });
                lines.retain(|&l| l >= 1 && l <= count);
                let text: Vec<_> = lines
                    .iter()
                    .map(|&l| format!("{l}| {}", clip(unit.line_text(l))))
                    .collect();
                json!({"path":path,"start":lines.first(),"end":lines.last(),"file_lines":count,
                    "parts":parts,"lines":text})
            })
            .collect();
        json!({"items":items,"omitted":self.omitted})
    }
}

/// The function around a line, or its module statement.
fn around(unit: &Unit, line: usize, most: usize) -> Option<Span> {
    unit.sem
        .nodes()
        .iter()
        .filter(|n| {
            matches!(
                n.kind(),
                AstKind::Function(_)
                    | AstKind::MethodDefinition(_)
                    | AstKind::VariableDeclaration(_)
                    | AstKind::ExpressionStatement(_)
            )
        })
        .map(|n| n.kind().span())
        .filter(|s| {
            let (a, b) = (unit.line(s.start), unit.line(s.end));
            (a..=b).contains(&line) && b - a < most
        })
        .max_by_key(|s| s.size())
}

/// Short functions that change what the declaration reads. The methods of its
/// own class are too many to show, the inputs name them.
pub(super) fn writers<'a>(
    engine: &mut Engine<'a, '_, '_>,
    inputs: &Value,
    out: &mut Excerpt<'a>,
) -> Result<()> {
    let changing = inputs["items"].as_array().into_iter().flatten();
    let before = out.omitted.len();
    for row in changing.filter(|r| r["stable"] == "no" && r["scope"] != "receiver") {
        for w in row["writers"].as_array().into_iter().flatten().take(3) {
            let line = w["line"].as_u64().unwrap_or(0) as usize;
            let Some(unit) = engine.units.get(strv(w, "path"))? else {
                continue;
            };
            if let Some(span) = around(&unit, line, WRITER_BODY) {
                out.declaration(&unit, span, "writer", strv(w, "owner"));
            }
        }
    }
    out.omitted.truncate(before);
    Ok(())
}

/// Code that has to change or be checked together with the declaration.
pub(super) fn surroundings<'a>(
    engine: &mut Engine<'a, '_, '_>,
    uses: &Uses,
    bodies: bool,
    limit: usize,
    out: &mut Excerpt<'a>,
) -> Result<()> {
    let rows = uses
        .rows
        .iter()
        .filter(|u| !crate::changes::test_path(&u.path));
    for u in rows.take(limit) {
        let Some(unit) = engine.units.get(&u.path)? else {
            continue;
        };
        if out.shown(&u.path, u.line) {
            continue;
        }
        let count = unit.text.lines().count();
        let mut lines: BTreeSet<_> =
            (u.line.saturating_sub(1).max(1)..=(u.line + 1).min(count)).collect();
        if bodies {
            if let Some(span) = around(&unit, u.line, USE_BODY) {
                types(&unit, span, out);
                let (a, b) = extent(&unit, span);
                lines.extend(a..=b);
            }
        }
        if bodies {
            imports(&unit, &lines, out);
        }
        out.add(&unit, lines, "use", &u.owner, None, false);
    }
    Ok(())
}

/// Target first, then the code it reaches, nearest first.
pub(super) fn choose<'a>(
    engine: &mut Engine<'a, '_, '_>,
    def: &Rc<Def<'a>>,
    callees: bool,
    out: &mut Excerpt<'a>,
) {
    let unit = &def.unit;
    let (first, last) = extent(unit, def.span);
    let (lines, total) = match last - first < WHOLE_BODY {
        true => ((first..=last).collect(), None),
        false => (critical(unit, def, &engine.steps), Some(last - first + 1)),
    };
    out.add(unit, lines.clone(), "target", &def.name, total, true);
    imports(unit, &lines, out);
    types(unit, def.span, out);
    if callees {
        reached(engine, (def, last - first < 14), out);
    }
    // Declarations of the state that the shown code reads.
    for input in engine.inputs.clone() {
        let Source::Symbol(unit, id) = &input.source else {
            continue;
        };
        if out.shown(&input.site.path, input.site.line) {
            let line = unit.line(unit.sem.scoping().symbol_span(*id).start);
            let lines = BTreeSet::from([line]);
            out.add(unit, lines, "state", &input.name, None, false);
        }
    }
}

/// The code that the target reaches, nearest first. The flag marks a target
/// that is hardly more than a wrapper.
fn reached<'a>(
    engine: &mut Engine<'a, '_, '_>,
    (def, thin): (&Rc<Def<'a>>, bool),
    out: &mut Excerpt<'a>,
) {
    let mut depth: BTreeMap<(String, u32), usize> = BTreeMap::new();
    // Definitions on the way to more than a change of memory or an open call.
    let mut decisive: HashSet<(String, u32)> = HashSet::new();
    // What the code behind a modeled call does is told by its model.
    let modeled: HashSet<_> = engine
        .steps
        .iter()
        .filter_map(|s| s.data.get("implementation").and_then(Value::as_str))
        .collect();
    let mut inner: HashSet<(String, u32)> = HashSet::new();
    for step in &engine.steps {
        let mut behind = false;
        for (i, link) in step.chain.iter().enumerate() {
            if let Some(t) = &link.target {
                let key = (
                    strv(t, "path").to_owned(),
                    t["line"].as_u64().unwrap_or(0) as u32,
                );
                behind |= modeled.contains(&*format!("{}:{}", key.0, key.1));
                if behind {
                    inner.insert(key);
                    continue;
                }
                let memory = step.kind.starts_with("mutation.") || step.kind == "dispatch";
                if !memory && !step.quiet() {
                    decisive.insert(key.clone());
                }
                let at = depth.entry(key).or_insert(i);
                *at = (*at).min(i);
            }
        }
    }
    let mut seen = HashSet::from([(def.unit.path.clone(), def.at)]);
    let mut callees: Vec<_> = engine
        .visited
        .iter()
        .filter(|d| seen.insert((d.unit.path.clone(), d.at)))
        .cloned()
        .collect();
    // Callees with effects first. Pure helpers follow in call order.
    callees.sort_by_key(|d| {
        let key = (d.unit.path.clone(), d.unit.line(d.at) as u32);
        depth.get(&key).map_or(100, |i| *i)
    });
    for d in callees {
        let (a, b) = extent(&d.unit, d.span);
        let name = match &d.class {
            Some(c) => format!("{}.{}", c.name, d.name),
            // Part of a body that is listed under its own name.
            None if d.name.is_empty() && out.shown(&d.unit.path, a) => continue,
            None if d.name.is_empty() => {
                // The function around it was left out.
                let around = |o: &Rc<Def>| {
                    o.unit.path == d.unit.path
                        && o.span != d.span
                        && o.span.contains_inclusive(d.span)
                };
                if engine.visited.iter().any(around) {
                    continue;
                }
                "callback".into()
            }
            None => d.name.clone(),
        };
        // The body of a thin wrapper is the code in question.
        let key = (d.unit.path.clone(), d.unit.line(d.at) as u32);
        let wrapped = thin && depth.get(&key) == Some(&0);
        let near = depth.get(&key).is_none_or(|&i| i == 0);
        if !near && !decisive.contains(&key) && b - a >= BOOKKEEPING {
            out.omit(&name);
            continue;
        }
        let pure = !depth.contains_key(&key);
        if pure && (inner.contains(&key) || d.name == "constructor" || b - a >= PURE_BODY) {
            out.omit(&name);
            continue;
        }
        if b - a < CALLEE_BODY {
            let lines = (a..=b).collect();
            out.add(&d.unit, lines, "callee", &name, None, wrapped);
        } else {
            let lines = critical(&d.unit, &d, &engine.steps);
            out.add(&d.unit, lines, "callee", &name, Some(b - a + 1), wrapped);
        }
    }
}

/// The imports that the shown code uses. An edit needs them as well as the
/// body.
fn imports<'a>(unit: &Rc<Unit<'a>>, code: &BTreeSet<usize>, out: &mut Excerpt<'a>) {
    let mut lines = BTreeSet::new();
    let scoping = unit.sem.scoping();
    let used = |id: &BindingIdentifier| {
        let symbol = id.symbol_id.get();
        let mut uses = symbol
            .into_iter()
            .flat_map(|s| scoping.get_resolved_references(s));
        uses.any(|r| {
            let at = unit.sem.nodes().kind(r.node_id()).span().start;
            code.contains(&unit.line(at))
        })
    };
    for item in &unit.program.body {
        if let Statement::ImportDeclaration(i) = item {
            let mut names = i.specifiers.iter().flatten();
            if !names.any(|s| used(s.local())) {
                continue;
            }
            lines.extend(unit.line(i.span.start)..=unit.line(i.span.end - 1));
        }
    }
    if lines.len() <= IMPORTS {
        out.add(unit, lines, "imports", "imports", None, false);
    }
}

/// A small class as it is, a large one as its member heads.
pub(super) fn outline<'a>(class: &Rc<ClassRef<'a>>, out: &mut Excerpt<'a>) {
    let unit = &class.unit;
    let (first, last) = extent(unit, class.class.span);
    if last - first < CLASS_BODY {
        let lines = (first..=last).collect();
        if out.add(unit, lines, "target", &class.name, None, false) {
            return;
        }
        out.omitted.clear();
    }
    // Heads only. A request for one of the members shows the rest.
    let mut lines = BTreeSet::from([unit.line(class.class.span.start)]);
    let members = class.class.body.body.iter();
    lines.extend(members.map(|item| unit.line(item.span().start)));
    let total = Some(last - first + 1);
    out.add(unit, lines, "target", &class.name, total, true);
}

/// Types of the same file that a piece of code is written in.
fn types<'a>(unit: &Rc<Unit<'a>>, code: Span, out: &mut Excerpt<'a>) {
    let scoping = unit.sem.scoping();
    for item in &unit.program.body {
        let item = match item {
            Statement::ExportNamedDeclaration(e) => e.declaration.as_ref(),
            _ => item.as_declaration(),
        };
        let (id, span) = match item {
            Some(Declaration::TSTypeAliasDeclaration(t)) => (&t.id, t.span),
            Some(Declaration::TSInterfaceDeclaration(t)) => (&t.id, t.span),
            _ => continue,
        };
        let used = id.symbol_id.get().is_some_and(|s| {
            scoping.get_resolved_references(s).any(|r| {
                let at = unit.sem.nodes().kind(r.node_id()).span().start;
                code.start <= at && at < code.end
            })
        });
        let (a, b) = extent(unit, span);
        if used && b - a < TYPE_BODY {
            out.add(unit, (a..=b).collect(), "type", &id.name, None, false);
        }
    }
}

fn clip(line: &str) -> String {
    let count = line.chars().count();
    if count <= WIDTH {
        return line.to_owned();
    }
    let start: String = line.chars().take(WIDTH).collect();
    format!("{start} … {} more characters", count - WIDTH)
}

/// Hand-written types next to a JavaScript file change together with it.
pub(super) fn typings<'a>(
    engine: &mut Engine<'a, '_, '_>,
    path: &str,
    name: &str,
    out: &mut Excerpt<'a>,
) -> Result<()> {
    let sibling = [(".js", ".d.ts"), (".mjs", ".d.mts"), (".cjs", ".d.cts")]
        .iter()
        .find_map(|(js, ts)| Some(format!("{}{ts}", path.strip_suffix(js)?)));
    let Some(sibling) = sibling else {
        return Ok(());
    };
    let Some(unit) = engine.units.get(&sibling)? else {
        return Ok(());
    };
    for n in unit.sem.nodes().iter() {
        let key = match n.kind() {
            AstKind::TSMethodSignature(m) => Some(m.key.span()),
            AstKind::TSPropertySignature(p) => Some(p.key.span()),
            AstKind::Function(f) => f.id.as_ref().map(|id| id.span),
            AstKind::VariableDeclarator(d) => Some(d.id.span()),
            AstKind::Class(c) => c.id.as_ref().map(|id| id.span),
            _ => None,
        };
        let named = key.is_some_and(|k| {
            unit.text[k.start as usize..k.end as usize]
                .split(':')
                .next()
                .map(str::trim)
                == Some(name)
        });
        if named {
            out.declaration(&unit, n.kind().span(), "types", name);
        }
    }
    Ok(())
}
