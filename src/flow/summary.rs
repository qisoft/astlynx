//! What a walk adds up to: how often each effect can happen, in which order,
//! and what is already done when something fails.
use super::*;

/// Effects that stay after a failure.
const DURABLE: &[&str] = &[
    "db.write",
    "network",
    "event",
    "fs.write",
    "storage.write",
    "process",
];

/// The reason of a step after which no code runs any more.
pub(super) const ENDS: &str = "ends the process";

pub(crate) fn durable(step: &Step) -> bool {
    DURABLE.contains(&step.kind.as_str())
}

/// An effect outside of this process.
pub(crate) fn outside(kind: &str) -> bool {
    DURABLE.contains(&kind) || matches!(kind, "db.read" | "fs.read" | "storage.read")
}

/// Local writes and bookkeeping do not reach the caller.
pub(crate) fn visible(step: &Step) -> bool {
    let own = step.local() && step.kind.starts_with("mutation.");
    !step.quiet() && !own
}

/// A mutation of something that outlives the call.
pub(crate) fn shared(step: &Step) -> bool {
    step.kind.starts_with("mutation.") && !step.local()
}

/// Steps with the guards that are still open while counting.
type Open<'s> = Vec<(&'s Step, Vec<&'s Guard>)>;

/// Fewest and most steps that one normal call runs. Branches of one decision
/// exclude each other, wherever the call path met it.
fn count(steps: Open, depth: usize) -> (usize, usize) {
    let decision = steps.iter().flat_map(|(_, guards)| guards).find(|g| {
        steps
            .iter()
            .any(|(_, other)| other.iter().any(|o| g.excludes(o)))
    });
    let Some(&decision) = decision.filter(|_| depth < 12) else {
        let sure = steps
            .iter()
            .filter(|(s, open)| s.once && !s.many && open.is_empty())
            .count();
        return (sure, steps.len());
    };
    let mut branches: BTreeMap<usize, Open> = BTreeMap::new();
    let mut rest = vec![];
    for (step, mut open) in steps {
        match open.iter().position(|g| g.at == decision.at) {
            Some(i) => {
                let branch = open.remove(i).branch;
                branches.entry(branch).or_default().push((step, open));
            }
            None => rest.push((step, open)),
        }
    }
    let complete = decision.of > 0 && branches.len() == decision.of;
    let bounds: Vec<_> = branches
        .into_values()
        .map(|b| count(b, depth + 1))
        .collect();
    let (low, high) = count(rest, depth + 1);
    let least = bounds.iter().map(|b| b.0).min().unwrap_or(0);
    let most = bounds.iter().map(|b| b.1).max().unwrap_or(0);
    (low + if complete { least } else { 0 }, high + most)
}

/// One row per kind and target scope, computed before any display limit.
pub(crate) fn kinds(steps: &[Step]) -> Vec<Value> {
    let mut groups: Vec<(String, Vec<&Step>)> = vec![];
    for s in steps.iter().filter(|s| visible(s)) {
        let key = match s.scope {
            Some(scope) if s.kind.starts_with("mutation.") => {
                format!("{} {}", s.kind, scope.name())
            }
            _ => s.kind.clone(),
        };
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, rows)) => rows.push(s),
            None => groups.push((key, vec![s])),
        }
    }
    groups.sort_by_key(|(k, rows)| {
        (
            rows[0].unknown(),
            k.starts_with("mutation."),
            matches!(k.as_str(), "log" | "timer"),
        )
    });
    groups
        .into_iter()
        .map(|(_, rows)| {
            let first = rows
                .iter()
                .find(|s| s.sure)
                .or_else(|| rows.iter().find(|s| s.timing.is_none()))
                .unwrap_or(&rows[0]);
            let many = rows.iter().any(|s| s.many);
            let open = rows
                .iter()
                .map(|s| (*s, s.guards.iter().collect()))
                .collect();
            let (low, high) = count(open, 0);
            let sure = rows.iter().filter(|s| s.sure).count();
            let mut out = json!({
                "kind": first.kind, "evidence": first.evidence,
                "at_least": sure.max(low),
                "at_most": if many { Value::Null } else { json!(high) },
                "sites": rows.iter().map(|s| s.site().at()).collect::<BTreeSet<_>>().len(),
                "first": first.site().json(),
                "via": via(first),
            });
            if let Some(scope) = first.scope {
                out["scope"] = json!(scope.name());
            }
            let count = |f: fn(&Step) -> bool| rows.iter().filter(|s| f(s)).count();
            for (key, n) in [
                ("deferred", count(|s| s.timing.is_some())),
                ("in_transaction", count(|s| s.transaction.is_some())),
                ("caught", count(|s| s.caught && s.kind == "error")),
            ] {
                if n > 0 {
                    out[key] = json!(n);
                }
            }
            out
        })
        .collect()
}

/// Functions between the inspected one and the site.
pub(crate) fn via(step: &Step) -> Vec<String> {
    let mut out: Vec<String> = step.chain.iter().skip(1).map(|l| l.owner.clone()).collect();
    out.retain(|n| !n.is_empty());
    out
}

/// Steps in evaluation order with their number, plus what a failure at each
/// fallible step leaves behind.
pub(crate) struct Sequence {
    pub rows: Vec<Value>,
    pub failures: Vec<Value>,
    pub awaits: Vec<Value>,
}

pub(super) fn can_fail(kind: &str) -> bool {
    matches!(
        kind,
        "error"
            | "network"
            | "db.write"
            | "db.read"
            | "fs.read"
            | "fs.write"
            | "storage.read"
            | "storage.write"
            | "dispatch"
    )
}

/// Handlers and finalizers run even if the block did not get to the step.
const UNFINISHED: &str = "the block may have ended before";

/// Members of one promise list run at the same time.
pub(super) const TOGETHER: &str = "same time";

/// The rest of a stored promise never runs before the code around is suspended.
/// From there on both go on in turn, in an order that nothing here tells.
pub(super) fn settle_late(steps: &mut Vec<Step>) {
    let groups: BTreeSet<_> = steps.iter().flat_map(|s| &s.groups).collect();
    let groups = groups.into_iter().filter(|g| g.1 == control::LATE);
    for &(group, _) in groups.copied().collect::<Vec<_>>().iter() {
        // Later callbacks tell their time on their own.
        let within = |s: &Step, member| s.timing.is_none() && s.groups.contains(&(group, member));
        let last = steps.iter().rposition(|s| within(s, control::AHEAD));
        let Some(last) = last else { continue };
        let after = steps.split_off(last + 1);
        let all = std::mem::take(steps).into_iter();
        let (late, first): (Vec<_>, Vec<_>) = all.partition(|s| within(s, control::LATE));
        steps.extend(first.into_iter().chain(late).chain(after));
    }
}

/// Why the first step can be done although it is listed after the second one,
/// or not be done although it is listed before.
pub(super) fn overlap(a: &Step, b: &Step) -> Option<&'static str> {
    let mut found = None;
    for (group, member) in &a.groups {
        let Some((_, other)) = b.groups.iter().find(|(id, _)| id == group) else {
            continue;
        };
        if *member == control::TRIED && member != other {
            found = Some(UNFINISHED);
            continue;
        }
        if *member == control::AHEAD && matches!(*other, control::LATE | control::UNSEEN) {
            continue;
        }
        // The code that did not wait has an order of its own.
        let own = |member| matches!(member, control::AHEAD | control::MEANWHILE);
        if own(*member) && own(*other) {
            continue;
        }
        if member != other {
            return Some(TOGETHER);
        }
        if *member == control::ROUND {
            found = found.or(Some("earlier round"));
        }
    }
    found
}

/// The same round never runs both. An earlier round can have run the other one.
fn excluded(a: &Step, b: &Step) -> bool {
    let looped = |g: &&(usize, usize)| g.1 == control::ROUND && b.groups.contains(g);
    if a.groups.iter().any(|g| looped(&g)) {
        return false;
    }
    a.guards
        .iter()
        .any(|g| b.guards.iter().any(|o| g.excludes(o)))
}

pub(crate) fn sequence(steps: &[Step]) -> Sequence {
    let mut rows = vec![];
    let mut failures: Vec<Value> = vec![];
    let mut awaits = vec![];
    // One row for each of them is enough.
    let mut racing = BTreeSet::new();
    // Nobody waits for these, so they may be done at any later point.
    let pending = |s: &Step| match s.timing {
        Some("promise" | "not awaited") => Some("not awaited"),
        Some("iteration") => Some("during an iteration"),
        _ => None,
    };
    let loose = |s: &Step| pending(s).is_some();
    let lasting = |s: &Step| (durable(s) || shared(s)) && (s.timing.is_none() || loose(s));
    // Effects that stay, by the number of their row.
    let kept: Vec<(usize, &Step)> = steps
        .iter()
        .filter(|s| visible(s))
        .enumerate()
        .filter(|(_, s)| lasting(s))
        .map(|(i, s)| (i + 1, s))
        .collect();
    // Shared state read before a suspension and written after it can be stale.
    let mut reads: BTreeMap<String, Vec<(&Step, Vec<&Step>)>> = BTreeMap::new();
    let mut n = 0;
    for step in steps {
        let resource = step.data.get("resource").and_then(Value::as_str);
        if step.quiet() {
            if step.timing.is_some() {
                continue;
            }
            if step.kind == "await" {
                for (read, waits) in reads.values_mut().flatten() {
                    if !excluded(read, step) {
                        waits.push(step);
                    }
                }
            } else if let Some(id) = resource {
                reads.entry(root(id)).or_default().push((step, vec![]));
            }
            continue;
        }
        // An increment reads and writes at once. A compound assignment does so
        // unless its right side suspends, so its own read counts.
        let compound = step.kind == "mutation.compound";
        if shared(step)
            && step.kind != "mutation.increment"
            && step.timing.is_none()
            && !racing.contains(&resource)
        {
            let mut latest = None;
            let all = resource.and_then(|id| reads.get(&root(id)));
            for (read, waits) in all.into_iter().flatten().rev() {
                // The write itself starts by reading its receiver.
                let (a, b) = (read.site(), step.site());
                let own = (&a.path, a.line, a.column) == (&b.path, b.line, b.column);
                let apart = excluded(read, step) || overlap(read, step) == Some(TOGETHER);
                if own && !compound || apart {
                    continue;
                }
                let latest = latest.get_or_insert(*read);
                let Some(wait) = waits.iter().find(|w| !excluded(w, step)) else {
                    // An older read may still supply the value.
                    continue;
                };
                let mut row = json!({"resource":resource,"read":read.site().json(),
                    "await":wait.site().json(),"write":step.site().json()});
                if !std::ptr::eq(*latest, *read) {
                    row["read_again"] = latest.site().json();
                }
                awaits.push(row);
                racing.insert(resource);
                break;
            }
        }
        if !visible(step) {
            continue;
        }
        n += 1;
        let mut row = item(step);
        row["step"] = json!(n);
        if can_fail(&step.kind) && !step.caught && step.timing.is_none() {
            let left: Vec<_> = kept
                .iter()
                .filter(|(_, d)| !excluded(d, step) && d.reason != ENDS)
                .filter_map(|(i, d)| {
                    let why = overlap(d, step).or(pending(d));
                    if loose(d) && *i > n {
                        return None;
                    }
                    let before = *i < n && why != Some(TOGETHER) && !loose(d);
                    if !before && why.is_none() {
                        return None;
                    }
                    let certain = before && d.sure && why != Some(UNFINISHED);
                    let mut row = json!({"step":i,"kind":d.kind,"certain":certain});
                    let told = !before || why == Some(UNFINISHED);
                    if let (true, Some(why)) = (told, why) {
                        row["why"] = json!(why);
                    }
                    // The spelling of a transaction does not prove a rollback,
                    // and events or requests are never part of one.
                    if d.transaction.is_some() && d.kind == "db.write" {
                        row["may_roll_back"] = json!(true);
                    }
                    Some(row)
                })
                .collect();
            if !left.is_empty() {
                failures.push(json!({"step":n,"kind":step.kind,"after":left}));
            }
        }
        rows.push(row);
    }
    Sequence {
        rows,
        failures,
        awaits,
    }
}

/// The value is a part of another object, such as `this.items[]`.
pub(super) fn nested(id: &str) -> bool {
    root(id) != id || id.starts_with("this.")
}

/// `this.items[].x` and `this.items` share storage.
fn root(id: &str) -> String {
    let start = id.rfind("::").map_or(0, |i| i + 2);
    let skip = if id[start..].starts_with("this.") {
        5
    } else {
        0
    };
    let from = start + skip;
    let end = id[from..].find(['.', '[']).map_or(id.len(), |i| from + i);
    id[..end].to_owned()
}

/// Storage name for people. Files are named only when they differ.
pub(crate) fn label(id: &str, path: &str) -> String {
    match id.rsplit_once("::") {
        Some((file, name)) => {
            let name = name.split('^').next().unwrap_or(name);
            let file = file.split(':').next().unwrap_or(file);
            if file == path {
                name.to_owned()
            } else {
                format!("{name} ({file})")
            }
        }
        None => id.to_owned(),
    }
}

/// One step as a report row.
pub(crate) fn item(step: &Step) -> Value {
    let site = step.site();
    let mut out = json!({
        "kind":step.kind,"evidence":step.evidence,"site":site.json(),
        "direct":step.chain.len()==1,"expr":site.via,"owner":site.owner,
        "certain":step.sure,
    });
    let set = |out: &mut Value, key: &str, value: Value| {
        out[key] = value;
    };
    let path = via(step);
    if !path.is_empty() {
        set(&mut out, "via", json!(path));
    }
    if step.many {
        set(&mut out, "repeats", json!(true));
    }
    if !step.guards.is_empty() {
        let mut texts: Vec<&str> = step.guards.iter().map(|g| g.text.as_str()).collect();
        let mut seen = HashSet::new();
        texts.retain(|t| seen.insert(*t));
        set(&mut out, "condition", json!(walk::all_of(&texts)));
    }
    if let Some(timing) = step.timing {
        set(&mut out, "timing", json!(timing));
    }
    if step.caught {
        set(&mut out, "caught", json!(true));
    }
    if let Some(at) = &step.transaction {
        set(&mut out, "transaction", json!(at));
    }
    if let Some(scope) = step.scope {
        set(&mut out, "scope", json!(scope.name()));
    }
    if step.unknown() {
        set(&mut out, "reason", json!(step.reason));
    }
    let known: Vec<_> = step
        .chain
        .iter()
        .filter_map(|l| {
            l.bindings
                .as_ref()
                .map(|b| format!("{}({b})", l.target.as_ref().map_or("", |t| strv(t, "name"))))
        })
        .collect();
    if !known.is_empty() {
        set(&mut out, "arguments", json!(known));
    }
    for (key, value) in &step.data {
        set(&mut out, key, value.clone());
    }
    out
}

/// Order of display when not every step fits. Smaller is more important.
pub(crate) fn rank(row: &Value) -> (usize, usize, usize, usize) {
    let kind = strv(row, "kind");
    (
        usize::from(row.get("timing").is_some()),
        match kind {
            "db.write" | "network" | "event" | "fs.write" | "transaction" | "storage.write" => 0,
            "error" | "time" | "random" | "db.read" | "fs.read" => 1,
            "log" | "timer" => 3,
            _ if row["evidence"] == "unknown" => 2,
            _ => 1,
        },
        row["via"].as_array().map_or(0, Vec::len),
        row["step"].as_u64().unwrap_or(0) as usize,
    )
}

/// The full call path of a step.
pub(crate) fn chain(step: &Step) -> Value {
    let mut out = item(step);
    out["chain"] = step
        .chain
        .iter()
        .map(|l| {
            let mut link = l.json();
            link["via"] = json!(l.via);
            link["from"] = json!(l.owner);
            if let Some(b) = &l.bindings {
                link["arguments"] = json!(b);
            }
            if let Some(t) = &l.target {
                link["definition"] = t.clone();
            }
            link
        })
        .collect();
    out
}

/// Evidence for protection against repeated or partial execution. Absence of
/// evidence is reported as unknown, never as unprotected or safe.
pub(crate) fn protection(steps: &[Step]) -> Value {
    let sent: Vec<_> = steps
        .iter()
        .filter(|s| {
            matches!(
                s.kind.as_str(),
                "network" | "db.write" | "event" | "fs.write" | "storage.write"
            )
        })
        .collect();
    let mut keys = vec![];
    for s in &sent {
        if let Some(key) = s.data.get("identity") {
            let mut row = key.clone();
            row["site"] = s.site().json();
            keys.push(row);
        }
    }
    let boundaries: BTreeSet<_> = steps.iter().filter_map(|s| s.transaction.clone()).collect();
    json!({
        "status":"unknown",
        "idempotency_keys":keys,
        "transactions":boundaries,
        // Only writes to the database roll back with it.
        "effects_outside_transactions":sent.iter().filter(|s| s.transaction.is_none() || s.kind != "db.write").count(),
    })
}
