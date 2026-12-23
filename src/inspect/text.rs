//! Readable cards. Exact source first, then facts that the source of one
//! function cannot show.
use super::*;

fn position(s: &Value) -> String {
    format!(
        "{}:{}:{}",
        strv(s, "path").escape_debug(),
        s["line"],
        s["column"]
    )
}

pub fn render(v: &Value) -> String {
    if v["op"] == "compare" {
        return comparison(v);
    }
    if v.get("coverage")
        .is_some_and(|c| c.get("effects").is_some())
    {
        return parsed(v);
    }
    plain(v)
}

fn at(s: &Value) -> String {
    format!("{}:{}", strv(s, "path").escape_debug(), s["line"])
}

fn rows<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v[key]["items"].as_array().map_or(&[], Vec::as_slice)
}

fn heading(v: &Value, key: &str, title: &str) -> String {
    let s = &v[key];
    let shown = rows(v, key).len();
    if s["more"] == true || s["observed"].as_u64().is_some_and(|n| n > shown as u64) {
        format!(
            "{title} ({shown} of {}{} shown)",
            s["observed"],
            if s["more"] == true && s["observed"] == json!(shown) {
                "+"
            } else {
                ""
            }
        )
    } else {
        title.to_owned()
    }
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

fn storage(id: &str, path: &str) -> String {
    match id.strip_prefix("state ") {
        Some(rest) => format!("state {}", flow::label(rest, path)),
        None => flow::label(id, path),
    }
}

/// Evidence in one character. The footer explains it.
fn mark(row: &Value) -> &'static str {
    match strv(row, "evidence") {
        "proven" => "",
        "unknown" => "?",
        _ => "~",
    }
}

/// How often one call that returns normally does something.
fn often(row: &Value) -> String {
    let low = row["at_least"].as_u64().unwrap_or(0);
    match row["at_most"].as_u64() {
        Some(high) if high == low => format!("{low}"),
        Some(high) => format!("{low}..{high}"),
        None => format!("{low}..many"),
    }
}

fn step(row: &Value) -> String {
    let site = &row["site"];
    let path = strv(site, "path");
    let mut out = strv(row, "kind").to_owned();
    out.push_str(mark(row));
    if let Some(method) = row["method"].as_str() {
        out.push_str(&format!(" {method}"));
    }
    if let Some(id) = row["resource"].as_str() {
        out.push_str(&format!(" {}", storage(id, path)));
    } else if let Some(t) = row["target"].as_str() {
        out.push_str(&format!(" {t}"));
    }
    out.push_str(&format!(" {}", at(site)));
    let via = names(&row["via"]);
    if !via.is_empty() {
        out.push_str(&format!(" via {}", via.join(" > ")));
    }
    let mut notes = vec![];
    if let Some(scope) = row["scope"].as_str() {
        notes.push(scope.to_owned());
    }
    if let Some(c) = row["condition"].as_str() {
        notes.push(format!("if {}", flow::compact(c, 90)));
    } else if row["certain"] == false && row.get("timing").is_none() && row["repeats"] != true {
        notes.push("maybe".into());
    }
    if row["repeats"] == true {
        notes.push("repeats".into());
    }
    if let Some(t) = row["timing"].as_str() {
        notes.push(match t {
            "not awaited" => "not awaited".into(),
            t => format!("later, {}", t.replace('_', " ")),
        });
    }
    if row["caught"] == true {
        notes.push("caught".into());
    }
    if row.get("transaction").is_some() {
        notes.push("in transaction".into());
    }
    let varies: Vec<_> = names(&row["varies_with"])
        .iter()
        .map(|x| storage(x, path))
        .collect();
    if let Some(key) = row["identity"]["key"].as_str() {
        let sources: Vec<_> = ["varies_with", "may_vary_with"]
            .iter()
            .flat_map(|k| names(&row["identity"][*k]))
            .map(|x| storage(&x, path))
            .collect();
        let mut note = format!("{key}: {}", strv(&row["identity"], "repeat"));
        if !sources.is_empty() {
            note.push_str(&format!(" ({})", sources.join(", ")));
        }
        notes.push(note);
    } else if !varies.is_empty() {
        notes.push(format!("input varies with {}", varies.join(", ")));
    }
    if row["evidence"] == "unknown" || matches!(strv(row, "kind"), "cycle") {
        notes.push(strv(row, "expr").to_owned());
        if let Some(r) = row["reason"].as_str() {
            notes.push(r.to_owned());
        }
    }
    if let Some(at) = row["implementation"].as_str() {
        notes.push(format!("implemented at {at}"));
    }
    if !notes.is_empty() {
        out.push_str(&format!(" · {}", notes.join(" · ")));
    }
    out
}

fn source(v: &Value, out: &mut Vec<String>) {
    for file in rows(v, "source") {
        let parts: Vec<_> = file["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| matches!(strv(p, "role"), "target" | "callee" | "writer"))
            .map(|p| {
                if p["partial"] == true && v["declaration"] == "class" {
                    let (name, lines) = (strv(p, "name"), &p["body_lines"]);
                    format!("{name} (heads in {lines} lines, inspect a member for its code and what that needs)")
                } else if p["partial"] == true {
                    format!("{} (key lines of {})", strv(p, "name"), p["body_lines"])
                } else {
                    strv(p, "name").to_owned()
                }
            })
            .collect();
        let all = file["lines"].as_array().map(Vec::len)
            == file["file_lines"].as_u64().map(|n| n as usize);
        let whole = all && file["clipped"] != true;
        out.push(format!(
            "source {}:{}-{}{}{}",
            strv(file, "path"),
            file["start"],
            file["end"],
            if whole { " whole file" } else { "" },
            if parts.is_empty() {
                String::new()
            } else {
                format!(" {}", parts.join(", "))
            }
        ));
        // Line numbers alone show the gaps of an outline.
        let outline = v["declaration"] == "class";
        let mut last = None;
        for line in names(&file["lines"]) {
            let n: Option<u64> = line.split('|').next().and_then(|n| n.parse().ok());
            if !outline && last.zip(n).is_some_and(|(a, b): (u64, u64)| b > a + 1) {
                out.push("…".into());
            }
            last = n;
            out.push(line);
        }
    }
    let own = strv(&v["location"], "path");
    let omitted: Vec<_> = v["source"]["omitted"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let path = match strv(o, "path") {
                path if path == own => "",
                path => path,
            };
            format!("{} {path}:{}-{}", strv(o, "name"), o["start"], o["end"])
        })
        .collect();
    if !omitted.is_empty() {
        out.push(format!("source not shown: {}", omitted.join(", ")));
    }
}

fn effects(v: &Value, out: &mut Vec<String>) {
    let Some(kinds) = v["effect_kinds"].as_array() else {
        return;
    };
    if kinds.is_empty() {
        out.push(if v["incomplete"] == true {
            "effects: none found, analysis incomplete".into()
        } else {
            "effects: none found".into()
        });
        return;
    }
    // Where to look matters only if the steps are not listed below.
    let listed = ["sequence", "effects", "paths"]
        .iter()
        .any(|k| v.get(*k).is_some() && v[*k]["more"] != true);
    let all: Vec<_> = kinds
        .iter()
        .map(|k| {
            let mut text = strv(k, "kind").to_owned();
            text.push_str(mark(k));
            if let Some(scope) = k["scope"].as_str() {
                text.push_str(&format!(" ({scope})"));
            }
            text.push_str(&format!(" {}", often(k)));
            if let Some(n) = k["deferred"].as_u64() {
                text.push_str(&format!(", {n} later"));
            }
            if !listed {
                text.push_str(&format!(" at {}", at(&k["first"])));
                let via = names(&k["via"]);
                if !via.is_empty() {
                    text.push_str(&format!(" via {}", via.join(" > ")));
                }
            }
            text
        })
        .collect();
    out.push(format!("effects per normal return: {}", all.join("; ")));
}

fn uses(v: &Value, key: &str, out: &mut Vec<String>) {
    if v.get(key).is_none() {
        return;
    }
    let section = &v[key];
    if rows(v, key).is_empty() {
        out.push(format!("{key}: none found"));
    } else {
        out.push(heading(v, key, key));
    }
    // Test files are named once. Their lines rarely decide anything.
    let (tests, code): (Vec<&Value>, Vec<&Value>) =
        rows(v, key).iter().partition(|r| r["test"] == true);
    let few = tests.len() <= 3;
    let mut files: Vec<(&str, usize)> = vec![];
    for r in &tests {
        match files.iter_mut().find(|(f, _)| *f == strv(r, "path")) {
            Some((_, n)) => *n += 1,
            None => files.push((strv(r, "path"), 1)),
        }
    }
    for r in code.into_iter().chain(tests.into_iter().filter(|_| few)) {
        let mut line = format!("  {} {}", at(r), strv(r, "access"));
        if r["owner"] != "<module>" {
            line.push_str(&format!(" in {}", strv(r, "owner")));
        }
        line.push_str(&format!(" · {}", strv(r, "via")));
        if r["test"] == true {
            line.push_str(" · test");
        }
        if r["resolved"] == false {
            line.push_str(" · receiver unresolved");
        }
        out.push(line);
    }
    if !few {
        let files: Vec<_> = files.iter().map(|(f, n)| format!("{f} ({n})")).collect();
        out.push(format!("  tests: {}", files.join(", ")));
    }
    let n = &section["same_name_unrelated"];
    if n.as_u64().is_some_and(|n| n > 0) {
        out.push(format!(
            "  {n} other uses of the name belong to other declarations"
        ));
    }
}

/// Whether the source section already contains the line of a site.
fn shown(v: &Value, site: &Value) -> bool {
    let head = format!("{}|", site["line"]);
    rows(v, "source").iter().any(|f| {
        f["path"] == site["path"] && names(&f["lines"]).iter().any(|l| l.starts_with(&head))
    })
}

fn inputs(v: &Value, out: &mut Vec<String>) {
    if v.get("inputs").is_none() {
        return;
    }
    if rows(v, "inputs").is_empty() {
        out.push("nonlocal inputs: none found".into());
        return;
    }
    out.push(heading(v, "inputs", "nonlocal inputs"));
    let fixed: Vec<_> = rows(v, "inputs")
        .iter()
        .filter(|r| r["stable"] == "yes")
        .map(|r| strv(r, "name"))
        .collect();
    if !fixed.is_empty() {
        out.push(format!("  constant: {}", fixed.join(", ")));
    }
    for r in rows(v, "inputs").iter().filter(|r| r["stable"] != "yes") {
        let mut line = format!("  {} ({})", strv(r, "name"), strv(r, "scope"));
        match strv(r, "stable") {
            "no" => {
                line.push_str(" CHANGES");
                let all = r["writers"].as_array().map_or(&[][..], Vec::as_slice);
                let writers: Vec<_> = all
                    .iter()
                    .take(6)
                    .map(|w| {
                        let site = if w["path"] == v["location"]["path"] {
                            format!("{}:{}", strv(w, "owner"), w["line"])
                        } else {
                            format!("{} {}", strv(w, "owner"), at(w))
                        };
                        if all.len() > 2 {
                            site
                        } else {
                            format!("{site} `{}`", flow::compact(strv(w, "via"), 60))
                        }
                    })
                    .collect();
                line.push_str(&if writers.is_empty() {
                    format!(" · {}", strv(r, "reason"))
                } else {
                    format!(" · written by {}", writers.join(", "))
                });
            }
            "unknown" => line.push_str(&format!(" may change · {}", strv(r, "reason"))),
            other => line.push_str(&format!(" {other}")),
        }
        if r["declared"].is_object() && !shown(v, &r["declared"]) {
            line.push_str(&format!(" · {}", at(&r["declared"])));
            line.push_str(&format!(" `{}`", strv(r, "text")));
        }
        out.push(line);
    }
}

fn parsed(v: &Value) -> String {
    let owner = v["owner"]
        .as_str()
        .map_or(String::new(), |o| format!("{o}."));
    let mut out = vec![format!(
        "{owner}{} {} {}",
        strv(v, "name").escape_debug(),
        strv(v, "declaration"),
        position(&v["location"])
    )];
    source(v, &mut out);
    for key in ["signature", "type", "handle"] {
        if let Some(x) = v.get(key) {
            out.push(format!("{key} {x}"));
        }
    }
    if let Some(also) = v["also_declared"].as_array() {
        let all: Vec<_> = also.iter().map(at).collect();
        out.push(format!("also declared at {}", all.join(", ")));
    }
    effects(v, &mut out);
    if v.get("sequence").is_some() && !rows(v, "sequence").is_empty() {
        out.push(heading(v, "sequence", "steps in order"));
        for r in rows(v, "sequence") {
            out.push(format!("  {} {}", r["step"], step(r)));
        }
    }
    let failures = rows(v, "after_failure");
    if !failures.is_empty() {
        let shown = 4;
        let mut text: Vec<_> = failures
            .iter()
            .take(shown)
            .map(|f| format!("{} leaves {}", f["step"], done(&f["after"])))
            .collect();
        if failures.len() > shown {
            text.push(format!("{} more", failures.len() - shown));
        }
        out.push(format!("failure at step: {} already done", text.join("; ")));
    }
    for r in v["state_across_await"].as_array().into_iter().flatten() {
        let again = match r["read_again"].is_object() {
            true => format!(" (and again {})", at(&r["read_again"])),
            false => String::new(),
        };
        out.push(format!(
            "state across await: {} read {}{again}, await {}, written {}. Concurrent calls can interleave.",
            storage(strv(r, "resource"), strv(&r["read"], "path")),
            at(&r["read"]),
            at(&r["await"]),
            at(&r["write"])
        ));
    }
    if let Some(p) = v.get("protection") {
        let keys = p["idempotency_keys"].as_array().map_or(0, Vec::len);
        let boundaries = p["transactions"].as_array().map_or(0, Vec::len);
        if keys == 0 && boundaries == 0 {
            out.push("protection against repeats or partial writes: no evidence, unknown".into());
        }
        for k in p["idempotency_keys"].as_array().into_iter().flatten() {
            out.push(format!(
                "protection: {} at {}, {}. Whether the receiver honors it is unknown.",
                strv(k, "key"),
                at(&k["site"]),
                strv(k, "repeat")
            ));
        }
    }
    inputs(v, &mut out);
    if v["stability"].is_object() {
        let s = &v["stability"];
        out.push(format!(
            "stable: {}{}",
            strv(s, "stable"),
            s["reason"]
                .as_str()
                .map_or(String::new(), |r| format!(" · {r}"))
        ));
    }
    for key in ["uses", "state", "reads", "writes"] {
        uses(v, key, &mut out);
    }
    if let Some(properties) = v["properties"].as_object() {
        for (k, p) in properties {
            let mut line = format!("{k} {}", strv(p, "evidence"));
            for risk in ["risk", "basis"].iter().filter_map(|k| p[*k].as_str()) {
                line.push_str(&format!(" · {risk}"));
            }
            if let Some(claim) = p.get("declared") {
                line.push_str(&format!(" {claim}"));
            }
            out.push(line);
        }
    }
    for key in ["effects", "mutations", "throws", "unknowns"] {
        if v.get(key).is_none() {
            continue;
        }
        if rows(v, key).is_empty() {
            out.push(format!("{key}: none found"));
            continue;
        }
        out.push(heading(v, key, key));
        for r in rows(v, key) {
            let expr = match shown(v, &r["site"]) {
                true => String::new(),
                false => format!(" · {}", strv(r, "expr")),
            };
            out.push(format!("  {}{expr}", step(r)));
        }
    }
    if v.get("paths").is_some() {
        out.push(heading(v, "paths", "paths"));
        for r in rows(v, "paths") {
            let links: Vec<_> = r["chain"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| {
                    let mut text = format!("{} {}", at(l), strv(l, "via"));
                    if let Some(a) = l["arguments"].as_str() {
                        text.push_str(&format!(" [{a}]"));
                    }
                    text
                })
                .collect();
            out.push(format!("  {}\n    {}", step(r), links.join("\n    -> ")));
        }
    }
    if !rows(v, "implementations").is_empty() {
        out.push(heading(v, "implementations", "possible targets"));
        for r in rows(v, "implementations") {
            let all: Vec<_> = r["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let owner = strv(c, "owner");
                    let dot = if owner.is_empty() { "" } else { "." };
                    let name = match strv(c, "name") {
                        "" => "function",
                        name => name,
                    };
                    format!("{owner}{dot}{name} {}", at(c))
                })
                .collect();
            out.push(format!(
                "  {} `{}` → {}{}",
                at(&r["site"]),
                strv(r, "via"),
                all.join(" | "),
                if r["more"] == true { " | more" } else { "" }
            ));
        }
    }
    for r in v["ruled_out"].as_array().into_iter().flatten().take(4) {
        out.push(format!(
            "not reached with these arguments: {} (`{}` is {})",
            at(&r["site"]),
            strv(r, "condition"),
            r["value"]
        ));
    }
    if v.get("tests").is_some() {
        let all: Vec<_> = rows(v, "tests")
            .iter()
            .map(|t| match strv(t, "owner") {
                "<module>" | "" => strv(t, "path").to_owned(),
                owner => format!("{} {owner}", strv(t, "path")),
            })
            .collect();
        out.push(if all.is_empty() {
            "tests: no test file reaches it through known calls".into()
        } else {
            format!("tests: {}", all.join(", "))
        });
    }
    for key in ["callers", "callees", "dependencies", "impact", "references"] {
        if v.get(key).is_none() {
            continue;
        }
        out.push(heading(v, key, key));
        for r in rows(v, key) {
            let mut line = format!("  {}", at(r));
            for field in ["match", "owner", "name", "detail"] {
                // The heading and the previous column already say it.
                let known = match field {
                    "owner" if key == "callees" => strv(v, "name"),
                    "detail" => strv(r, "name"),
                    _ => "",
                };
                let text = r[field].as_str().map(|x| x.split('@').next().unwrap());
                if let Some(x) = text.filter(|x| *x != known) {
                    line.push_str(&format!(" {}", x.escape_debug()));
                }
            }
            if let Some(depth) = r["depth"].as_u64() {
                line.push_str(&format!(" depth={depth}"));
            }
            if r["definition"].is_object() {
                line.push_str(&format!(" → {}", at(&r["definition"])));
            }
            out.push(line);
        }
        if let Some(b) = v[key]["basis"].as_str() {
            out.push(format!("  {b}"));
        }
    }
    if v["verification"].is_object() {
        let r = &v["verification"];
        out.push(format!(
            "language server: {} · {} `{}`{}",
            strv(r, "status"),
            at(&r["site"]),
            strv(r, "call"),
            if r["definition"].is_object() {
                format!(" → {}", at(&r["definition"]))
            } else {
                String::new()
            }
        ));
    }
    if v["possible_conflicts"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        out.push(format!(
            "possible contract conflicts {}",
            v["possible_conflicts"]
        ));
    }
    let unchecked: Vec<_> = v["coverage"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, s)| s.as_str().is_some_and(|s| s.starts_with("not checked")))
        .map(|(k, _)| k.as_str())
        .collect();
    if !unchecked.is_empty() {
        out.push(format!("not checked: {}", unchecked.join(", ")));
    }
    let mut gaps = vec![];
    if let Some(n) = v["unknown_count"].as_u64().filter(|n| *n > 0) {
        gaps.push(format!("{n} unresolved calls (marked ?)"));
    }
    if v["truncated"] == true {
        gaps.push("analysis limit reached".into());
    }
    if v["partial_extraction"] == true {
        gaps.push("syntax errors in the file".into());
    }
    if let Some(n) = v["skipped"].as_array().map(Vec::len).filter(|n| *n > 0) {
        gaps.push(format!("{n} files skipped"));
    }
    if let Some(reason) = v["selection"].as_str() {
        gaps.push(reason.to_owned());
    }
    if v["incomplete"] == true && gaps.is_empty() {
        let recursive = v["effect_kinds"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k["kind"] == "cycle"));
        gaps.push(match recursive {
            true => "recursive calls are followed once".into(),
            false => "a part of the code or its uses was not followed".into(),
        });
    }
    if !gaps.is_empty() {
        out.push(format!("incomplete: {}", gaps.join(", ")));
    }
    if v.get("refresh").is_some() {
        out.push(format!("refresh {}", v["refresh"]));
    }
    let source = rows(v, "source");
    if !source.is_empty() {
        let clipped = source.iter().any(|file| file["clipped"] == true);
        out.push(format!(
            "Numbered lines are the exact current file{}. An edit can quote them without another read.",
            if clipped { " except those that end in `… more characters`" } else { "" }
        ));
    }
    out.push("Static analysis. ~ inferred from a name or model, ? unresolved. Not found does not prove absence.".into());
    out.join("\n")
}

fn comparison(v: &Value) -> String {
    let mut out = vec![format!("{} {}", strv(v, "name"), strv(v, "status"))];
    let r = &v["rebinding"];
    if v["status"] != "compared" {
        out.push(format!(
            "rebinding {} · {}",
            strv(r, "status"),
            strv(r, "reason")
        ));
        for c in rows(v, "candidates") {
            out.push(format!("  {}", position(c)));
        }
        return out.join("\n");
    }
    out.push(format!(
        "{} → {} · matched by {}",
        at(&v["before"]),
        at(&v["location"]),
        strv(r, "by")
    ));
    let changed = v["changed"].as_object();
    if changed.is_none_or(|c| c.is_empty()) {
        out.push("no known fact changed".into());
    }
    for (key, c) in changed.into_iter().flatten() {
        if key == "signature" {
            out.push(format!(
                "signature\n  - {}\n  + {}",
                strv(c, "before"),
                strv(c, "after")
            ));
            continue;
        }
        out.push(format!(
            "{key} -{} +{}",
            c["removed_count"], c["added_count"]
        ));
        for (mark, side) in [("-", "removed"), ("+", "added"), ("moved", "moved")] {
            for row in names(&c[side]) {
                out.push(format!("  {mark} {row}"));
            }
        }
    }
    let files = names(&v["changed_dependencies"]);
    if !files.is_empty() {
        out.push(format!(
            "changed files behind the card: {}",
            files.join(", ")
        ));
    }
    let tests: Vec<_> = rows(v, "tests")
        .iter()
        .map(|t| format!("{} {}", strv(t, "path"), strv(t, "owner")))
        .collect();
    out.push(if tests.is_empty() {
        "affected tests: none known".into()
    } else {
        format!("affected tests: {}", tests.join(", "))
    });
    if v["incomplete"] == true {
        let gaps = names(&v["gaps"]);
        out.push(match gaps.is_empty() {
            true => "incomplete".into(),
            false => format!(
                "incomplete, {}. Changes there stay unseen.",
                gaps.join(", ")
            ),
        });
    }
    out.push("Facts are inferred. Preview and approval still apply to edits.".into());
    out.join("\n")
}

fn plain(v: &Value) -> String {
    let mut lines = vec![format!(
        "{} · {} · inferred",
        strv(v, "name").escape_debug(),
        strv(v, "status")
    )];
    if v["location"].is_object() {
        lines.push(position(&v["location"]))
    }
    for key in ["signature", "type", "handle", "warning"] {
        if let Some(x) = v.get(key) {
            lines.push(format!("{key} {x}"))
        }
    }
    if let Some(properties) = v["properties"].as_object() {
        for (k, p) in properties {
            let mut line = format!("{k} {}", strv(p, "evidence"));
            for risk in ["risk", "basis"].iter().filter_map(|k| p[*k].as_str()) {
                line.push_str(&format!(" · {risk}"))
            }
            if let Some(claim) = p.get("declared") {
                line.push_str(&format!(" {claim}"))
            }
            lines.push(line);
        }
    }
    for k in [
        "candidates",
        "callers",
        "callees",
        "dependencies",
        "impact",
        "references",
        "effects",
        "mutations",
        "throws",
        "unknowns",
        "paths",
        "state",
        "reads",
        "writes",
    ] {
        let section = &v[k];
        let Some(items) = section["items"].as_array() else {
            continue;
        };
        lines.push(format!(
            "{k} {}/{}{}",
            items.len(),
            section["observed"],
            if section["more"] == true { "+" } else { "" }
        ));
        if let Some(b) = section["basis"].as_str() {
            lines.push(b.into())
        }
        for item in items {
            if k == "paths" {
                let mut chain = vec![format!(
                    "  {} {}",
                    strv(item, "kind").escape_debug(),
                    strv(item, "evidence")
                )];
                if let Some(steps) = item["chain"].as_array() {
                    for step in steps {
                        let mut text =
                            format!("{} {}", position(step), strv(step, "via").escape_debug());
                        for key in ["scope", "condition", "timing"] {
                            if let Some(value) = step.get(key) {
                                text.push_str(&format!(" {key}={value}"))
                            }
                        }
                        chain.push(text);
                    }
                }
                if let Some(site) = item.get("site") {
                    chain.push(position(site))
                }
                if let Some(reason) = item.get("reason").filter(|_| item["evidence"] == "unknown") {
                    chain.push(reason.to_string())
                }
                lines.push(chain.join(" → "));
                continue;
            }
            let site = item.get("site").unwrap_or(item);
            let mut parts = vec![position(site)];
            if let Some(detail) = item.get("detail").filter(|_| item["match"].is_string()) {
                parts.push(detail.to_string());
            }
            for field in [
                "kind",
                "evidence",
                "match",
                "access",
                "name",
                "owner",
                "via",
                "scope",
                "target",
                "condition",
                "timing",
                "reason",
                "depth",
                "parent",
            ] {
                if let Some(val) = item.get(field).filter(|x| !x.is_null()) {
                    parts.push(match field {
                        "condition" | "depth" | "parent" => format!("{field}={val}"),
                        _ => val
                            .as_str()
                            .map(|s| s.escape_debug().to_string())
                            .unwrap_or_else(|| val.to_string()),
                    });
                }
            }
            for key in ["timing_at", "condition_at"] {
                if let Some(at) = item.get(key) {
                    parts.push(format!("{key}={}", position(at)))
                }
            }
            if item["direct"] == false {
                parts.push("transitive".into())
            }
            if let Some(target) = item.get("definition") {
                parts.push(format!("→ {}", position(target)))
            }
            lines.push(format!("  {}", parts.join(" ")));
        }
    }
    for key in [
        "incomplete",
        "truncated",
        "partial_extraction",
        "output_limited",
        "unknown_count",
        "possible_conflicts",
        "refresh",
        "skipped",
    ] {
        if let Some(x) = v
            .get(key)
            .filter(|x| **x != false && **x != 0 && x.as_array().is_none_or(|a| !a.is_empty()))
        {
            if let Some(a) = x.as_array().filter(|_| key == "skipped") {
                lines.push(format!("skipped {}", a.len()))
            } else {
                lines.push(format!("{key} {x}"))
            }
        }
    }
    lines.push("Syntax candidates. Absence of risk is not a guarantee.".into());
    lines.join("\n")
}

/// Steps that are done when another one fails. `?` marks steps that may not
/// have run.
fn done(after: &Value) -> String {
    let mut runs: Vec<(u64, u64, bool, &str)> = vec![];
    for a in after.as_array().into_iter().flatten() {
        let step = a["step"].as_u64().unwrap_or(0);
        let certain = a["certain"] == true;
        match runs.last_mut() {
            Some((_, end, same, why))
                if *end + 1 == step && *same == certain && *why == strv(a, "why") =>
            {
                *end = step
            }
            _ => runs.push((step, step, certain, strv(a, "why"))),
        }
    }
    let text: Vec<_> = runs
        .iter()
        .map(|(start, end, certain, why)| {
            let mark = match (*certain, why.is_empty()) {
                (true, _) => String::new(),
                (_, true) => "?".into(),
                _ => format!("? ({why})"),
            };
            match end - start {
                0 => format!("{start}{mark}"),
                _ => format!("{start}-{end}{mark}"),
            }
        })
        .collect();
    text.join(",")
}
