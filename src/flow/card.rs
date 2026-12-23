//! Assembles the sections of an inspect card from one walk.
use super::{
    resolve::Item,
    source::{choose, extent, outline, surroundings, typings, writers, Excerpt, Scope, WHOLE_BODY},
    state::Uses,
    *,
};
use crate::inspect::section;

const TRACED: &[&str] = &[
    "source",
    "inputs",
    "sequence",
    "effects",
    "mutations",
    "throws",
    "unknowns",
    "paths",
    "properties",
    "purity",
    "determinism",
    "idempotence",
    "transactions",
    "invariants",
];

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
    /// The request names the sections that it wants.
    pub narrow: bool,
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
    let mut source = Excerpt::new();
    // A change of the declaration is judged by the code around it, and edited
    // there. What it calls stays the same.
    let changing = wants(&["source"]) && wants(&["tests", "callers", "references", "impact"]);
    v["declaration"] = json!(match &item {
        Item::Callable(def) if def.class.is_some() => "method",
        Item::Callable(_) | Item::Made(..) => "function",
        Item::Class(_) => "class",
        Item::Field(..) => "field",
        Item::Symbol(..) => "variable",
    });
    if let Item::Made(unit, id, _) = &item {
        if wants(&["source"]) {
            let name = unit.sem.scoping().symbol_name(*id);
            source.declaration(unit, unit.declaration(*id).1.span(), "target", name);
        }
    }
    let code = match &item {
        Item::Callable(def) => {
            let this = engine.literal_of(def)?;
            Some(Rc::new(Closure::new(def.clone(), None, this)))
        }
        Item::Made(_, _, c) => Some(c.clone()),
        _ => None,
    };
    match &item {
        Item::Callable(_) | Item::Made(..) => {
            let code = code.unwrap();
            let def = &code.def;
            if let Some(class) = &def.class {
                v["owner"] = json!(class.name);
            }
            if traced {
                engine.run(&code)?;
                trace(&mut engine, def, fields, limit, v)?;
                coverage["effects"] = json!(if engine.limited { "bounded" } else { "checked" });
                if wants(&["source"]) {
                    let scope = match (changing, options.narrow) {
                        (true, _) => Scope::Own,
                        (_, true) => Scope::Reached,
                        _ => Scope::Whole,
                    };
                    choose(&mut engine, def, scope, &mut source)?;
                    writers(&mut engine, &v["inputs"], &mut source)?;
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
            // Member heads are the signature of a class.
            if wants(&["source", "signature", "properties"]) {
                outline(class, &mut source);
            }
        }
        Item::Field(class, name, fixed) => {
            v["owner"] = json!(class.name);
            coverage["effects"] = json!("not applicable");
            if wants(&["source"]) {
                let span = match members::own_member(class, name, *fixed, false) {
                    Some(members::Member::Property(_, p)) => p.span,
                    Some(members::Member::Param(_, p)) => p.span,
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
    if changing || wants(&["uses", "state", "reads", "writes"]) {
        let uses = engine.item_uses(&item)?;
        let rows = use_rows(&uses);
        for key in ["uses", "state", "reads", "writes"] {
            if !fields.contains(key) {
                continue;
            }
            let selected: Vec<_> = rows
                .iter()
                .chain(
                    &uses
                        .unresolved
                        .iter()
                        .map(|u| {
                            let mut row = u.json();
                            row["resolved"] = json!(false);
                            row
                        })
                        .collect::<Vec<_>>(),
                )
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
            let escaped = uses
                .rows
                .iter()
                .filter(|u| state::escapes(u.access))
                .count();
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
                    source: Source::Symbol(unit.clone(), *id),
                },
                Item::Field(class, name, fixed) => Input {
                    id: String::new(),
                    name: name.clone(),
                    home: Home::Receiver,
                    site: blank(),
                    source: Source::Member(class.clone(), name.clone(), *fixed),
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
            let code = matches!(item, Item::Callable(_) | Item::Made(..) | Item::Class(_));
            if !code || changing {
                surroundings(&mut engine, &uses, code, limit, &mut source)?;
            }
        }
    } else {
        coverage["uses"] = json!("not checked");
    }
    if wants(&["source"]) {
        typings(&mut engine, strv(d, "path"), strv(d, "name"), &mut source)?;
    }
    if !source.empty() {
        v["source"] = source.json();
    }
    v["coverage"] = coverage;
    if options.edge.is_some() {
        v["edge_applied"] = json!(engine.overridden);
    }
    let mut files = engine.units.paths();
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
    let mut constants: Vec<String> = vec![];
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
            if row["stable"] == "yes" {
                constants.push(input.id.clone());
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
            section(v, "inputs", rows, engine.limited, limit);
        }
    }
    let kinds: BTreeSet<&str> = steps
        .iter()
        .filter(|s| summary::visible(s))
        .map(|s| s.kind.as_str())
        .collect();
    let contract = &engine.units.graph.config["contracts"][&def.name];
    let (mut properties, mut conflicts) = crate::graph::properties(&kinds, contract);
    let settled = |k: &&str| *k == "error" || k.starts_with("mutation.");
    // The parts of a constant are constant as well.
    let constant = |source: &String| {
        let id = source.strip_prefix(MAYBE).unwrap_or(source);
        let mut all = constants.iter();
        all.any(|c: &String| {
            let rest = id.strip_prefix(c.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
        })
    };
    let known = !engine.limited && kinds.iter().all(settled) && engine.depends.iter().all(constant);
    if known && unstable.is_empty() && has(&["determinism", "properties"]) {
        // Every call was followed, and every part of the result has a source.
        properties["determinism"]["basis"] =
            json!("the result depends only on arguments and constants");
        if properties["determinism"]["evidence"] == "unknown" {
            properties["determinism"]["evidence"] = json!("inferred");
        }
    }
    if !unstable.is_empty() {
        let names: Vec<_> = unstable.iter().map(|(_, n)| n.as_str()).collect();
        let changes = unstable.iter().any(|(no, _)| *no);
        let text = format!(
            "reads {} that {}",
            names.join(", "),
            if changes {
                "changes between calls"
            } else {
                "may change between calls"
            }
        );
        let p = &mut properties["determinism"];
        p["risk"] = json!(match p["risk"].as_str() {
            Some(old) => format!("{old}; {text}"),
            None => text,
        });
        if p["evidence"] == "unknown" {
            p["evidence"] = json!("inferred");
        }
        if contract["determinism"] == true && !conflicts.contains(&"determinism") {
            conflicts.push("determinism");
            p["possible_conflict"] = json!(true);
        }
    }
    v["possible_conflicts"] = json!(conflicts);
    for name in crate::inspect::PROPERTIES {
        if fields.contains("properties") || fields.contains(name) {
            let p = &properties[name];
            let mut row = json!({"evidence":p["evidence"]});
            for k in ["risk", "basis", "declared"] {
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
        let mut s = summary::sequence(&steps);
        let more = s.rows.len() > limit;
        if more {
            // Show what matters most, still in evaluation order.
            s.rows.sort_by_key(summary::rank);
            let mut rest = s.rows.split_off(limit);
            s.rows.sort_by_key(|r| r["step"].as_u64());
            s.rows.append(&mut rest);
        }
        section(v, "sequence", s.rows, engine.limited, limit);
        // Failure facts refer to steps by number, also to hidden ones.
        if !s.failures.is_empty() {
            let count = s.failures.len();
            let shown: BTreeSet<_> = v["sequence"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["step"].as_u64())
                .collect();
            s.failures
                .sort_by_key(|f| f["step"].as_u64().is_none_or(|n| !shown.contains(&n)));
            v["after_failure"] = json!({"items":s.failures.into_iter().take(limit).collect::<Vec<_>>(),
                "observed":count,"more":more && count > limit});
        }
        if !s.awaits.is_empty() {
            if s.awaits.len() > limit {
                v["output_limited"] = json!(true);
            }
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
    if let Some(step) = steps
        .iter()
        .find(|s| s.callee.is_some() && s.timing.is_none() && s.reason != "parameter callback")
    {
        let (detail, name) = step.callee.as_ref().unwrap();
        let mut edge = step.site().json();
        edge["detail"] = json!(detail);
        edge["name"] = json!(name);
        v["open_edge"] = edge;
    }
    engine.steps = steps;
    Ok(())
}

/// Questions about many declarations. Each file is parsed once.
pub(crate) struct Lookup<'a, 'g, 'db> {
    engine: Engine<'a, 'g, 'db>,
}
impl<'a, 'g, 'db> Lookup<'a, 'g, 'db> {
    pub fn new(graph: &'g Graph<'db>, pool: &'a Pool) -> Self {
        Self {
            engine: Engine::new(graph, pool),
        }
    }

    /// A file was not read because of the limits of one query.
    pub fn limited(&self) -> bool {
        self.engine.units.limited || self.engine.limited
    }

    fn node(&mut self, row: &Value) -> Result<Option<(Rc<Unit<'a>>, u32)>> {
        let Some(unit) = self.engine.units.get(strv(row, "path"))? else {
            return Ok(None);
        };
        let at = unit.offset(
            row["line"].as_u64().unwrap_or(0) as usize,
            row["column"].as_u64().unwrap_or(0) as usize,
        );
        Ok(at.map(|at| (unit, at)))
    }

    /// Name of the object variable that holds a declaration.
    pub fn holder(&mut self, row: &Value) -> Result<Option<String>> {
        let Some((unit, at)) = self.node(row)? else {
            return Ok(None);
        };
        let nodes = unit.sem.nodes();
        if let Some(AstKind::StaticMemberExpression(m)) =
            unit.names().get(&at).map(|&node| nodes.kind(node))
        {
            return Ok(match m.object.get_inner_expression() {
                Expression::Identifier(id) => Some(id.name.to_string()),
                _ => None,
            });
        }
        let property = nodes
            .iter()
            .find(|n| matches!(n.kind(), AstKind::ObjectProperty(p) if p.key.span().start == at));
        let Some(property) = property else {
            return Ok(None);
        };
        Ok(
            match unwrap_parent(&unit, nodes.parent_id(property.id())).1 {
                AstKind::VariableDeclarator(v) => {
                    v.id.get_binding_identifier().map(|id| id.name.to_string())
                }
                _ => None,
            },
        )
    }

    /// Position of the name of a function that is assigned right here, or of the
    /// function if it has none.
    pub fn literal(&mut self, row: &Value) -> Result<Option<(usize, usize)>> {
        let Some((unit, at)) = self.node(row)? else {
            return Ok(None);
        };
        let Some(&node) = unit.names().get(&at) else {
            return Ok(None);
        };
        let nodes = unit.sem.nodes();
        let AstKind::StaticMemberExpression(target) = nodes.kind(node) else {
            return Ok(None);
        };
        let AstKind::AssignmentExpression(a) = nodes.parent_kind(node) else {
            return Ok(None);
        };
        if a.left.span() != target.span {
            return Ok(None);
        }
        Ok(match a.right.get_inner_expression() {
            Expression::FunctionExpression(f) => {
                let start = f.id.as_ref().map_or(f.span.start, |id| id.span.start);
                Some(unit.pos(start))
            }
            Expression::ArrowFunctionExpression(f) => Some(unit.pos(f.span.start)),
            _ => None,
        })
    }

    /// The name receives a function, as in `target.name = function () {}`.
    pub fn assigned(&mut self, row: &Value) -> Result<bool> {
        let Some((unit, at)) = self.node(row)? else {
            return Ok(false);
        };
        let Some(&node) = unit.names().get(&at) else {
            return Ok(false);
        };
        let target = matches!(
            unit.sem.nodes().kind(node),
            AstKind::StaticMemberExpression(_)
        ) && matches!(
            unit.sem.nodes().parent_kind(node),
            AstKind::AssignmentExpression(_)
        );
        if !target {
            return Ok(false);
        }
        let (line, column) = unit.pos(at);
        let item = self.engine.item(&unit.path, line, column)?;
        Ok(matches!(item, Some(Item::Callable(_) | Item::Made(..))))
    }
}
