//! Compare one graph page with exact spellings in the same indexed generation.
//! Text can corroborate a location but cannot prove a binding.
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

const MAX_FILES: usize = 512;
const MAX_BYTES: u64 = 16 << 20;
const MAX_HITS: usize = 4096;
const MAX_DEFS: usize = 500;
const MAX_SAMPLES: usize = 12;

pub(crate) fn requested(q: &Value) -> Result<bool> {
    let Some(value) = q.get("cross_check") else {
        return Ok(false);
    };
    ensure!(value.is_boolean(), "expected boolean cross_check");
    if value == false {
        return Ok(false);
    }
    ensure!(
        matches!(strv(q, "op"), "callers" | "impact" | "references") && q["changed"] != true,
        "cross_check requires callers, references or impact without --changed"
    );
    let name = strv(q, "name");
    ensure!(
        (1..=180).contains(&name.chars().count()) && name.chars().all(route::identifier),
        "cross_check expects an identifier (1 to 180 characters)"
    );
    ensure!(
        q.get("verify_lsp").is_none_or(Value::is_boolean),
        "expected boolean verify_lsp"
    );
    ensure!(
        q.get("provider")
            .is_none_or(|v| v.is_string() && q["verify_lsp"] == true),
        "provider requires verify_lsp"
    );
    Ok(true)
}

type Position = (usize, usize);

fn position(site: &Value) -> Position {
    (
        site["line"].as_u64().unwrap() as usize,
        site["column"].as_u64().unwrap() as usize,
    )
}

// Some grammars anchor the call on the receiver, others on the identifier.
// Only shift the position when the actual source contains that prefix.
fn terminal(site: &Value, source: &str, hits: &BTreeMap<Position, usize>) -> Option<Position> {
    let (line, col) = position(site);
    if site.get("match").is_none() {
        return Some((line, col));
    }
    let detail = strv(site, "detail");
    if detail.chars().count() >= crate::parser::DETAIL_LIMIT {
        return None;
    }
    let Some(prefix) = detail.strip_suffix(strv(site, "name")) else {
        return Some((line, col));
    };
    let end = match prefix.rsplit_once('\n') {
        Some((_, tail)) => (line + prefix.matches('\n').count(), tail.len() + 1),
        None => (line, col + prefix.len()),
    };
    // A hit cap can separate a receiver from a same-spelled method.
    // Never use the receiver itself as corroboration in that case.
    if hits
        .get(&end)
        .is_some_and(|&offset| !source[..offset].ends_with(prefix))
    {
        return None;
    }
    Some(end)
}

#[derive(Default)]
struct Scan {
    files: usize,
    unavailable: usize,
    limited: bool,
    hits: usize,
    possible: usize,
    samples: Vec<Value>,
}

impl Scan {
    fn compare(
        &mut self,
        path: &str,
        source: &str,
        name: &str,
        sites: &mut [&mut Value],
        definitions: &[Value],
        limit: usize,
    ) {
        self.files += 1;
        let mut hits = BTreeMap::new();
        let (mut line, mut start, mut previous) = (1, 0, 0);
        for (offset, _) in source.match_indices(name) {
            if source[..offset].ends_with(route::identifier)
                || source[offset + name.len()..].starts_with(route::identifier)
            {
                continue;
            }
            if self.hits == MAX_HITS {
                self.limited = true;
                break;
            }
            for (i, _) in source[previous..offset].match_indices('\n') {
                line += 1;
                start = previous + i + 1;
            }
            previous = offset;
            hits.insert((line, offset - start + 1), offset);
            self.hits += 1;
        }
        let mut accounted = BTreeSet::new();
        for site in sites {
            let Some(pos) = terminal(site, source, &hits) else {
                continue;
            };
            if hits.contains_key(&pos) {
                accounted.insert(pos);
                site["text_match"] = json!("exact");
            } else if !self.limited {
                site["text_match"] = json!("unmatched");
            }
        }
        for d in definitions.iter().filter(|d| d["path"] == path) {
            accounted.insert(position(d));
        }
        for ((line, column), offset) in hits {
            if accounted.contains(&(line, column)) {
                continue;
            }
            self.possible += 1;
            if self.samples.len() < limit {
                let call_hint = source[offset + name.len()..].trim_start().starts_with('(');
                self.samples
                    .push(json!({"path":path,"line":line,"column":column,"call_hint":call_hint}));
            }
        }
    }
}

pub(crate) fn attach(
    graph: &graph::Graph,
    q: &Value,
    status: &Value,
    page: &mut Value,
    limit: usize,
) -> Result<()> {
    let name = strv(q, "name");
    let mut defs = graph.rows("definitions", name, None, MAX_DEFS + 1)?;
    let mut warnings = Vec::new();
    if defs.len() > MAX_DEFS {
        defs.truncate(MAX_DEFS);
        warnings.push("definitions_truncated");
    }
    if page["truncated"] == true {
        warnings.push("graph_truncated");
    }
    if status["refresh"] == "watch-hit" {
        warnings.push("watch_hit");
    }
    if status["skipped"].as_array().is_some_and(|a| !a.is_empty()) {
        warnings.push("skipped_files");
    }
    let sample_limit = limit.min(MAX_SAMPLES);
    let mut coverage = graph.rows("coverage", "", None, sample_limit + 1)?;
    if !coverage.is_empty() {
        warnings.push("partial_extraction");
        page["coverage_truncated"] = json!(coverage.len() > sample_limit);
        coverage.truncate(sample_limit);
        page["partial_extraction"] = Value::Array(coverage);
    }
    if !graph.rows("diagnostics", "", None, 1)?.is_empty() {
        warnings.push("diagnostics");
    }

    let mut by_path = BTreeMap::<String, Vec<&mut Value>>::new();
    let mut ambiguous = 0;
    for site in page["items"].as_array_mut().unwrap() {
        if site["name"] != name {
            site["text_match"] = json!("other_symbol");
            continue;
        }
        if site["match"] == "name" || (q["op"] == "references" && defs.len() > 1) {
            ambiguous += 1;
        }
        site["text_match"] = json!("unchecked");
        by_path
            .entry(strv(site, "path").to_owned())
            .or_default()
            .push(site);
    }

    // Prioritize files on the graph page even when they sort after the file cap.
    let mut paths: Vec<_> = by_path.keys().cloned().collect();
    let mut stmt = graph
        .c
        .prepare_cached("SELECT path FROM files WHERE root=? ORDER BY path LIMIT ?")?;
    let rows = stmt.query_map(rusqlite::params![graph.root, MAX_FILES + 1], |r| {
        r.get::<_, String>(0)
    })?;
    for row in rows {
        let path = row?;
        if !by_path.contains_key(&path) {
            paths.push(path);
        }
    }
    let mut scan = Scan::default();
    let mut remaining = MAX_BYTES;
    let mut lookup = graph
        .c
        .prepare_cached("SELECT blob FROM files WHERE root=? AND path=?")?;
    for (i, path) in paths.into_iter().enumerate() {
        if i >= MAX_FILES || remaining == 0 || scan.limited {
            scan.limited = true;
            break;
        }
        let blob = lookup.query_row([graph.root, &path], |r| r.get::<_, String>(0))?;
        match context::read(Path::new(graph.root), &path, &blob, &mut remaining) {
            Ok(source) => scan.compare(
                &path,
                &source,
                name,
                &mut by_path.remove(&path).unwrap_or_default(),
                &defs,
                sample_limit,
            ),
            Err("read limit") => {
                scan.limited = true;
                break;
            }
            Err(_) => scan.unavailable += 1,
        }
    }
    if scan.limited {
        warnings.push("scan_limit");
    }
    if scan.unavailable > 0 {
        warnings.push("unavailable_sources");
    }
    if !warnings.is_empty() {
        page["incomplete"] = json!(true);
    }
    let count = |label: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|site| site["text_match"] == label)
            .count()
    };
    page["cross_check"] = json!({
        "completeness":"unknown", "warnings":warnings,
        "indexed_definitions":defs.len(), "ambiguous":ambiguous,
        "exact":count("exact"), "unmatched":count("unmatched"), "unchecked":count("unchecked"), "other_symbol":count("other_symbol"),
        "files_scanned":scan.files,"unavailable":scan.unavailable,"text_hits":scan.hits,
        "possible_misses":scan.possible, "samples_omitted":scan.possible - scan.samples.len(),
    });
    page["possible_misses"] = Value::Array(scan.samples);
    Ok(())
}

pub(crate) fn verification(
    home: &Path,
    root: &Path,
    modules: &[languages::Language],
    q: &Value,
    page: &mut Value,
) {
    let ambiguous_refs = q["op"] == "references" && page["cross_check"]["ambiguous"] != 0;
    let eligible = page["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|site| site["text_match"] == "exact" && (ambiguous_refs || site["match"] == "name"));
    let status = if q["verify_lsp"] != true {
        "not_requested"
    } else if let Some(site) = eligible {
        graph::verify_site(home, root, modules, q, site);
        let verification = &site["verification"];
        let result = &verification["result"];
        if verification.get("unavailable").is_some() {
            "unavailable"
        } else if result.is_null() || result.as_array().is_some_and(Vec::is_empty) {
            "empty"
        } else {
            "response"
        }
    } else {
        "no_eligible_site"
    };
    page["cross_check"]["lsp"] = json!(status);
}
