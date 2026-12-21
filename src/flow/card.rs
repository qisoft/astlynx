//! Assembles the sections of an inspect card from one walk.
use super::{resolve::Item, state::Uses, *};
use crate::inspect::section;
use std::collections::BTreeMap;

/// Source budget of one card in bytes, line heads included.
const SOURCE: usize = 9000;
const WHOLE_FILE: usize = 70;
const WHOLE_BODY: usize = 90;
const CALLEE_BODY: usize = 45;

const TRACED: &[&str] = &[
    "source", "inputs", "sequence", "effects", "mutations", "throws", "unknowns", "paths",
    "properties", "purity", "determinism", "idempotence", "transactions", "invariants",
];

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
fn extent(unit: &Unit, span: Span) -> (usize, usize) {
    let nodes = unit.sem.nodes();
    let mut start = span.start;
    let end = span.end;
    for n in nodes.iter() {
        let s = n.kind().span();
        if s.start < start
            && s.end >= end
            && matches!(
                n.kind(),
                AstKind::ExportNamedDeclaration(_)
                    | AstKind::ExportDefaultDeclaration(_)
                    | AstKind::VariableDeclaration(_)
            )
            && s.size() < span.size() + 200
        {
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
            first = from.max(first.saturating_sub(6));
        }
    }
    (first, last)
}

/// Lines of a long body that decide what it does.
fn critical(unit: &Unit, def: &Def, steps: &[Step]) -> BTreeSet<usize> {
    let span = def.span;
    let mut out = BTreeSet::new();
    let (first, last) = extent(unit, span);
    let head = def
        .call
        .body()
        .map_or(first, |b| unit.line(b.span.start));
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
    close_gaps(&mut out, 1);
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

struct Source<'a> {
    pieces: Vec<Piece>,
    omitted: Vec<String>,
    left: usize,
    units: HashMap<String, Rc<Unit<'a>>>,
}

impl<'a> Source<'a> {
    fn shown(&self, path: &str, line: usize) -> bool {
        self.pieces
            .iter()
            .any(|p| p.path == path && p.lines.contains(&line))
    }

    fn add(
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
        let cost: usize = 40
            + lines
                .iter()
                .map(|&l| unit.line_text(l).len() + 6)
                .sum::<usize>();
        if cost > self.left && !force {
            if !self.omitted.iter().any(|n| n == name) {
                self.omitted.push(name.to_owned());
            }
            return false;
        }
        self.left = self.left.saturating_sub(cost);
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

    fn declaration(
        &mut self,
        unit: &Rc<Unit<'a>>,
        span: Span,
        role: &'static str,
        name: &str,
    ) -> bool {
        let (a, b) = extent(unit, span);
        self.add(unit, (a..=b).collect(), role, name, None, false)
    }

    fn json(&self) -> Value {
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
        let items: Vec<_> = files
            .into_iter()
            .map(|(path, mut lines, parts)| {
                close_gaps(&mut lines, 1);
                let unit = &self.units[path];
                let count = unit.text.lines().count();
                lines.retain(|&l| l >= 1 && l <= count);
                let text: Vec<_> = lines
                    .iter()
                    .map(|&l| format!("{l}| {}", unit.line_text(l)))
                    .collect();
                json!({"path":path,"start":lines.first(),"end":lines.last(),"file_lines":count,
                    "parts":parts,"lines":text})
            })
            .collect();
        json!({"items":items,"omitted":self.omitted})
    }
}

fn declaration_text(unit: &Unit, line: usize) -> String {
    compact(unit.line_text(line), 110)
}

fn use_rows(uses: &Uses) -> Vec<Value> {
    let mut rows: Vec<_> = uses
        .rows
        .iter()
        .map(|u| (crate::changes::test_path(&u.path), u.json()))
        .collect();
    rows.sort_by_key(|(test, r)| {
        (
            *test,
            strv(r, "path").to_owned(),
            r["line"].as_u64(),
            r["column"].as_u64(),
        )
    });
    rows.dedup_by(|a, b| a.1 == b.1);
    rows.into_iter()
        .map(|(test, mut r)| {
            if test {
                r["test"] = json!(true);
            }
            r
        })
        .collect()
}

pub(crate) struct Options<'q> {
    pub limit: usize,
    /// A language server resolved this call. Source, then target position.
    pub edge: Option<&'q Value>,
}

/// Fill the card of one JS/TS declaration. False when its position cannot be
/// matched to a parsed declaration.
pub(crate) fn card(
    graph: &Graph,
    d: &Value,
    fields: &BTreeSet<&str>,
    options: &Options,
    v: &mut Value,
) -> Result<bool> {
    let pool = Pool::new();
    let mut engine = Engine::new(graph, &pool);
    let limit = options.limit;
    let (line, column) = (
        d["line"].as_u64().unwrap_or(0) as usize,
        d["column"].as_u64().unwrap_or(0) as usize,
    );
    let Some(item) = engine.item(strv(d, "path"), line, column)? else {
        return Ok(false);
    };
    if let Some(edge) = options.edge {
        let at = |v: &Value| {
            (
                strv(v, "path").to_owned(),
                v["line"].as_u64().unwrap_or(0) as usize,
                v["column"].as_u64().unwrap_or(0) as usize,
            )
        };
        engine.resolve_site(at(&edge["from"]), at(&edge["to"]));
    }
    let wants = |names: &[&str]| names.iter().any(|n| fields.contains(n));
    let mut coverage = json!({});
    let traced = wants(TRACED);
    let mut source = Source {
        pieces: vec![],
        omitted: vec![],
        left: SOURCE,
        units: HashMap::new(),
    };
    v["declaration"] = json!(match &item {
        Item::Callable(def) if def.class.is_some() => "method",
        Item::Callable(_) => "function",
        Item::Class(_) => "class",
        Item::Field(..) => "field",
        Item::Symbol(..) => "variable",
    });
    match &item {
        Item::Callable(def) => {
            if let Some(class) = &def.class {
                v["owner"] = json!(class.name);
            }
            if traced {
                engine.run(def)?;
                trace(&mut engine, def, fields, limit, v)?;
                coverage["effects"] = json!(if engine.limited { "bounded" } else { "checked" });
                if wants(&["source"]) {
                    choose(&mut engine, def, &mut source);
                }
            } else {
                coverage["effects"] = json!("not checked");
                coverage["inputs"] = json!("not checked");
            }
            if traced && !wants(&["inputs", "determinism", "purity", "properties"]) {
                coverage["inputs"] = json!("not checked");
            }
        }
        Item::Class(class) => {
            coverage["effects"] = json!("not checked, inspect a method");
            if wants(&["source"]) {
                outline(class, &mut source);
            }
        }
        Item::Field(class, name) => {
            v["owner"] = json!(class.name);
            coverage["effects"] = json!("not applicable");
            if wants(&["source"]) {
                let span = match resolve::own_member(class, name, false, false) {
                    Some(resolve::Member::Property(_, p)) => p.span,
                    Some(resolve::Member::Param(_, p)) => p.span,
                    _ => class.class.span,
                };
                source.declaration(&class.unit, span, "target", name);
            }
        }
        Item::Symbol(unit, id) => {
            coverage["effects"] = json!("not applicable");
            if wants(&["source"]) {
                let span = unit.declaration(*id).1.span();
                let (a, b) = extent(unit, span);
                let name = unit.sem.scoping().symbol_name(*id);
                let lines = (a..=b.min(a + WHOLE_BODY)).collect();
                source.add(unit, lines, "target", name, None, true);
            }
        }
    }
    if wants(&["uses", "state", "reads", "writes"]) {
        let uses = engine.item_uses(&item)?;
        let rows = use_rows(&uses);
        for key in ["uses", "state", "reads", "writes"] {
            if !fields.contains(key) {
                continue;
            }
            let selected: Vec<_> = rows
                .iter()
                .chain(&uses.unresolved.iter().map(|u| {
                    let mut row = u.json();
                    row["resolved"] = json!(false);
                    row
                }).collect::<Vec<_>>())
                .filter(|r| match key {
                    "reads" => !matches!(strv(r, "access"), "write" | "delete" | "mutate"),
                    // An unclassified method of the object can change it.
                    "writes" => state::writes(strv(r, "access")) || r["access"] == "receiver_call",
                    _ => true,
                })
                .cloned()
                .collect();
            section(v, key, selected, uses.more, limit);
            v[key]["basis"] = json!("resolved bindings");
            v[key]["same_name_unresolved"] = json!(uses.unresolved.len());
            v[key]["same_name_unrelated"] = json!(uses.unrelated);
            let escaped = uses.rows.iter().filter(|u| state::escapes(u.access)).count();
            if key != "uses" && escaped > 0 {
                v[key]["escapes"] = json!(escaped);
            }
        }
        coverage["uses"] = json!(if uses.more { "bounded" } else { "checked" });
        if !uses.unresolved.is_empty() {
            v["incomplete"] = json!(true);
        }
        if matches!(item, Item::Symbol(..) | Item::Field(..)) && wants(&["state"]) {
            let input = match &item {
                Item::Symbol(unit, id) => Input {
                    id: String::new(),
                    name: String::new(),
                    home: Home::Module,
                    site: blank(),
                    source: super::Source::Symbol(unit.clone(), *id),
                },
                Item::Field(class, name) => Input {
                    id: String::new(),
                    name: name.clone(),
                    home: Home::Receiver,
                    site: blank(),
                    source: super::Source::Member(class.clone(), name.clone()),
                },
                _ => unreachable!(),
            };
            let mut stability = engine.stability(&input)?;
            for key in ["writers", "escapes"] {
                stability.as_object_mut().unwrap().remove(key);
            }
            v["stability"] = stability;
        }
        if wants(&["source"]) {
            // The code around each use, while the budget lasts.
            for u in uses.rows.iter().take(limit) {
                if let Some(unit) = engine.units.get(&u.path)? {
                    if source.shown(&u.path, u.line) || matches!(item, Item::Callable(_)) {
                        continue;
                    }
                    let from = u.line.saturating_sub(1).max(1);
                    let to = (u.line + 1).min(unit.text.lines().count());
                    source.add(&unit, (from..=to).collect(), "use", &u.owner, None, false);
                }
            }
        }
    } else {
        coverage["uses"] = json!("not checked");
    }
    if wants(&["source"]) {
        v["source"] = source.json();
    }
    v["coverage"] = coverage;
    let mut files: Vec<_> = engine
        .visited
        .iter()
        .map(|d| d.unit.path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    files.truncate(64);
    v["dependencies_seen"] = json!(files);
    engine.libraries_used(v)?;
    if engine.limited || engine.units.limited {
        v["incomplete"] = json!(true);
    }
    Ok(true)
}

fn blank() -> Link {
    Link {
        path: String::new(),
        line: 0,
        column: 0,
        via: String::new(),
        owner: String::new(),
        bindings: None,
        target: None,
    }
}

fn trace<'a>(
    engine: &mut Engine<'a, '_, '_>,
    def: &Rc<Def<'a>>,
    fields: &BTreeSet<&str>,
    limit: usize,
    v: &mut Value,
) -> Result<()> {
    let steps = std::mem::take(&mut engine.steps);
    let unknown = steps.iter().filter(|s| s.unknown()).count();
    v["unknown_count"] = json!(unknown);
    if engine.limited || unknown > 0 || steps.iter().any(|s| s.kind == "cycle") {
        v["incomplete"] = json!(true);
    }
    v["truncated"] = json!(engine.limited);
    v["effect_kinds"] = json!(summary::kinds(&steps));
    if engine.assumed > 0 {
        v["assumed_builtin_calls"] = json!(engine.assumed);
    }
    if !engine.pruned.is_empty() {
        v["ruled_out"] = json!(engine.pruned.iter().take(limit).collect::<Vec<_>>());
    }
    if !engine.candidates.is_empty() {
        let rows = engine.candidates.clone();
        section(v, "implementations", rows, false, limit);
    }
    let has = |names: &[&str]| names.iter().any(|n| fields.contains(n));
    let mut unstable = vec![];
    if has(&["inputs", "determinism", "purity", "properties"]) {
        let mut rows = vec![];
        for input in engine.inputs.clone() {
            let mut row = engine.stability(&input)?;
            row["name"] = json!(input.name);
            row["scope"] = json!(input.home.name());
            row["read"] = input.site.json();
            row["owner"] = json!(input.site.owner);
            if let Some(line) = row["declared"]["line"].as_u64() {
                if let Some(unit) = engine.units.get(strv(&row["declared"], "path"))? {
                    row["text"] = json!(declaration_text(&unit, line as usize));
                }
            }
            if row["stable"] == "no" || row["stable"] == "unknown" {
                unstable.push((row["stable"] == "no", input.name.clone()));
            }
            rows.push(row);
        }
        rows.sort_by_key(|r| match strv(r, "stable") {
            "no" => 0,
            "unknown" => 1,
            "no writer found" => 2,
            _ => 3,
        });
        if has(&["inputs"]) {
            section(v, "inputs", rows, engine.inputs.len() >= 64, limit);
        }
    }
    let kinds: BTreeSet<&str> = steps
        .iter()
        .filter(|s| summary::visible(s))
        .map(|s| s.kind.as_str())
        .collect();
    let contract = &engine.units.graph.config["contracts"][&def.name];
    let (mut properties, conflicts) = crate::graph::properties(&kinds, contract);
    v["possible_conflicts"] = json!(conflicts);
    if !unstable.is_empty() {
        let names: Vec<_> = unstable.iter().map(|(_, n)| n.as_str()).collect();
        let changes = unstable.iter().any(|(no, _)| *no);
        let text = format!(
            "reads {} that {}",
            names.join(", "),
            if changes { "changes between calls" } else { "may change between calls" }
        );
        let p = &mut properties["determinism"];
        p["risk"] = json!(match p["risk"].as_str() {
            Some(old) => format!("{old}; {text}"),
            None => text,
        });
        if p["evidence"] == "unknown" {
            p["evidence"] = json!("inferred");
        }
    }
    for name in crate::inspect::PROPERTIES {
        if fields.contains("properties") || fields.contains(name) {
            let p = &properties[name];
            let mut row = json!({"evidence":p["evidence"]});
            for k in ["risk", "declared"] {
                if !p[k].is_null() {
                    row[k] = p[k].clone();
                }
            }
            v["properties"][name] = row;
        }
    }
    if has(&["idempotence", "transactions"]) {
        v["protection"] = summary::protection(&steps);
    }
    if has(&["sequence"]) {
        let s = summary::sequence(&steps);
        let more = s.rows.len() > limit;
        section(v, "sequence", s.rows, engine.limited, limit);
        // Failure facts refer to steps by number, also to hidden ones.
        if !s.failures.is_empty() {
            let count = s.failures.len();
            v["after_failure"] = json!({"items":s.failures.into_iter().take(limit).collect::<Vec<_>>(),
                "observed":count,"more":more && count > limit});
        }
        if !s.awaits.is_empty() {
            v["state_across_await"] = json!(s.awaits.into_iter().take(limit).collect::<Vec<_>>());
        }
    }
    for key in ["effects", "throws", "mutations", "unknowns", "paths"] {
        if !fields.contains(key) {
            continue;
        }
        let mut rows: Vec<_> = steps
            .iter()
            .filter(|s| !s.quiet())
            .filter(|s| match key {
                "throws" => s.kind == "error",
                "mutations" => s.kind.starts_with("mutation."),
                "unknowns" => s.unknown() || s.kind == "cycle",
                _ => true,
            })
            .collect();
        if key == "effects" {
            rows.sort_by_key(|s| (s.local(), s.unknown()));
        }
        let rows = rows
            .into_iter()
            .map(|s| {
                if key == "paths" {
                    summary::chain(s)
                } else {
                    summary::item(s)
                }
            })
            .collect();
        section(v, key, rows, engine.limited, limit);
    }
    // One call a language server could settle.
    if let Some(step) = steps.iter().find(|s| {
        s.callee.is_some() && s.timing.is_none() && s.reason != "parameter callback"
    }) {
        let (detail, name) = step.callee.as_ref().unwrap();
        let mut edge = step.site().json();
        edge["detail"] = json!(detail);
        edge["name"] = json!(name);
        v["open_edge"] = edge;
    }
    engine.steps = steps;
    Ok(())
}

/// Target first, then the code it reaches, nearest first.
fn choose<'a>(engine: &mut Engine<'a, '_, '_>, def: &Rc<Def<'a>>, out: &mut Source<'a>) {
    let unit = &def.unit;
    let (first, last) = extent(unit, def.span);
    let count = unit.text.lines().count();
    if last - first < WHOLE_BODY {
        let lines = if count <= WHOLE_FILE {
            (1..=count).collect()
        } else {
            (first..=last).collect()
        };
        out.add(unit, lines, "target", &def.name, None, true);
    } else {
        let lines = critical(unit, def, &engine.steps);
        out.add(unit, lines, "target", &def.name, Some(last - first + 1), true);
    }
    // Declarations of the state that the target reads.
    for input in engine.inputs.clone() {
        if let super::Source::Symbol(unit, id) = &input.source {
            let line = unit.line(unit.sem.scoping().symbol_span(*id).start);
            out.add(
                unit,
                BTreeSet::from([line]),
                "state",
                &input.name,
                None,
                false,
            );
        }
    }
    let mut depth: BTreeMap<(String, u32), usize> = BTreeMap::new();
    for step in &engine.steps {
        for (i, link) in step.chain.iter().enumerate() {
            if let Some(t) = &link.target {
                let key = (
                    strv(t, "path").to_owned(),
                    t["line"].as_u64().unwrap_or(0) as u32,
                );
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
            None if d.name.is_empty() => "callback".into(),
            None => d.name.clone(),
        };
        if b - a < CALLEE_BODY {
            out.add(&d.unit, (a..=b).collect(), "callee", &name, None, false);
        } else {
            let lines = critical(&d.unit, &d, &engine.steps);
            out.add(&d.unit, lines, "callee", &name, Some(b - a + 1), false);
        }
    }
}

/// A small class as it is, a large one as its member heads.
fn outline<'a>(class: &Rc<ClassRef<'a>>, out: &mut Source<'a>) {
    let unit = &class.unit;
    let (first, last) = extent(unit, class.class.span);
    if last - first < 2 * WHOLE_BODY {
        let lines = (first..=last).collect();
        if out.add(unit, lines, "target", &class.name, None, false) {
            return;
        }
        out.omitted.clear();
    }
    let mut lines = BTreeSet::from([first]);
    lines.extend(first..=unit.line(class.class.body.span.start));
    for item in &class.class.body.body {
        let from = unit.line(item.span().start);
        let to = match item {
            ClassElement::MethodDefinition(m) => m
                .value
                .body
                .as_ref()
                .map_or(unit.line(m.span.end - 1), |b| unit.line(b.span.start)),
            _ => unit.line(item.span().end - 1),
        };
        lines.extend(from..=to.min(from + 6));
    }
    let total = Some(last - first + 1);
    out.add(unit, lines, "target", &class.name, total, true);
}

/// Name of the class or object variable that holds a declaration.
pub(crate) fn holder(graph: &Graph, row: &Value) -> Result<String> {
    let pool = Pool::new();
    let mut units = Units::new(graph, &pool);
    let none = || Ok("<module>".to_owned());
    let Some(unit) = units.get(strv(row, "path"))? else {
        return none();
    };
    let at = unit.offset(
        row["line"].as_u64().unwrap_or(0) as usize,
        row["column"].as_u64().unwrap_or(0) as usize,
    );
    let Some(at) = at else { return none() };
    let nodes = unit.sem.nodes();
    for n in nodes.iter() {
        if let AstKind::ObjectProperty(p) = n.kind() {
            if p.key.span().start == at {
                if let AstKind::VariableDeclarator(v) =
                    unwrap_parent(&unit, nodes.parent_id(n.id())).1
                {
                    if let Some(id) = v.id.get_binding_identifier() {
                        return Ok(id.name.to_string());
                    }
                }
            }
        }
    }
    none()
}
