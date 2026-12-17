//! Opt-in task routing. A lexical answer never opens the index.
use crate::*;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

pub const TASKS: [&str; 4] = ["locate", "references", "impact", "rename"];
const MAX_ENTRIES: usize = 8192;
const MAX_BYTES: u64 = 16 << 20;
const MAX_FILE: u64 = 2 << 20;
const MAX_HITS: usize = 8;

pub(crate) enum Plan {
    Lexical(Value),
    Graph(&'static str),
}

pub(crate) fn identifier(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

pub(crate) fn plan(root: &Path, modules: &[languages::Language], q: &Value) -> Result<Plan> {
    let task = strv(q, "task");
    ensure!(
        TASKS.contains(&task),
        "expected task locate, references, impact or rename"
    );
    let name = strv(q, "name");
    ensure!(
        (1..=180).contains(&name.chars().count()) && name.chars().all(identifier),
        "expected identifier (1 to 180 characters)"
    );
    let find = q["op"] == "find";
    for key in q.as_object().unwrap().keys() {
        ensure!(
            matches!(
                key.as_str(),
                "root" | "op" | "task" | "name" | "limit" | "format"
            ) || if find {
                matches!(key.as_str(), "file" | "max_tokens" | "budget")
            } else {
                matches!(key.as_str(), "verify_lsp" | "provider" | "reuse_lsp")
            },
            "unsupported {} field {key}",
            strv(q, "op")
        );
    }
    ensure!(
        q.get("format").is_none_or(|v| v == "text" || v == "json"),
        "expected text or json"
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
    let limit = q
        .get("limit")
        .map_or(Some(40), Value::as_u64)
        .filter(|n| (1..=500).contains(n))
        .context("limit must be 1 to 500")?;
    if find {
        ensure!(
            q.get("file")
                .is_none_or(|v| v.as_str().is_some_and(|s| !s.is_empty())),
            "source file required"
        );
        return Ok(Plan::Graph("task requires indexed source evidence"));
    }
    match task {
        "impact" => Ok(Plan::Graph("impact requires transitive callers")),
        "rename" => Ok(Plan::Graph(
            "read-only rename analysis uses definitions, references and callers. Preview with rename by name, then apply the approved token",
        )),
        _ if q["verify_lsp"] == true => Ok(Plan::Graph("requested verification needs call sites")),
        _ => probe(root, modules, name, task, limit as usize),
    }
}

// A keyword is only a ranking hint. If repeated hits lack a single clear
// declaration, let the parser handle methods, overloads and shadowing.
fn declaration_hint(before: &str, after: &str) -> bool {
    // Method declarations can share a spelling with a free function.
    // Look past type parameters in signatures such as save<T>(value: T).
    let after = after.trim_start();
    let after = if after.starts_with('<') {
        after
            .split_once('(')
            .filter(|(params, _)| params.trim_end().ends_with('>'))
            .map_or(after, |(params, _)| &after[params.len()..])
    } else {
        after
    };
    if after
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .is_some_and(|(_, tail)| tail.trim_start().starts_with(['{', ':']))
    {
        return true;
    }
    matches!(
        before.trim_end().rsplit(|c| !identifier(c)).next(),
        Some(
            "fn" | "def"
                | "function"
                | "class"
                | "struct"
                | "enum"
                | "interface"
                | "type"
                | "const"
                | "let"
                | "var"
                | "trait"
        )
    )
}

fn probe(
    root: &Path,
    modules: &[languages::Language],
    name: &str,
    task: &str,
    limit: usize,
) -> Result<Plan> {
    let walk = scan::source_walk(root);
    let mut hits = vec![];
    let mut declarations = 0;
    let mut remaining = MAX_BYTES;
    let mut incomplete = false;
    for (i, entry) in walk.enumerate() {
        if i >= MAX_ENTRIES || remaining == 0 {
            incomplete = true;
            break;
        }
        let entry = entry?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry
            .path()
            .strip_prefix(root)?
            .to_str()
            .context("invalid filename")?;
        if !languages::for_path(modules, path).is_some_and(|m| m.parses()) {
            continue;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path())?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_FILE.min(remaining) {
            incomplete = true;
            continue;
        }
        let mut bytes = vec![];
        remaining -= file.take(meta.len()).read_to_end(&mut bytes)? as u64;
        let Ok(source) = std::str::from_utf8(&bytes) else {
            incomplete = true;
            continue;
        };
        for (offset, _) in source.match_indices(name) {
            let before = &source[..offset];
            let after = &source[offset + name.len()..];
            if before.ends_with(identifier) || after.starts_with(identifier) {
                continue;
            }
            if hits.len() == MAX_HITS {
                return Ok(Plan::Graph("more than eight exact text matches"));
            }
            let prefix = before.rsplit('\n').next().unwrap();
            let hint = declaration_hint(prefix, after);
            declarations += usize::from(hint);
            if declarations > 1 {
                return Ok(Plan::Graph("multiple possible declarations"));
            }
            hits.push(
                json!({"path":path,"line":before.bytes().filter(|&b| b==b'\n').count()+1,
                "column":prefix.len()+1,"name":name,"declaration_hint":hint}),
            );
        }
    }
    if hits.len() > 1 && declarations != 1 {
        return Ok(Plan::Graph("repeated matches without a clear declaration"));
    }
    hits.sort_by(|a, b| {
        let preferred = |hit: &Value| hit["declaration_hint"] == (task == "locate");
        preferred(b)
            .cmp(&preferred(a))
            .then_with(|| strv(a, "path").cmp(strv(b, "path")))
    });
    let reason = match (incomplete, hits.len()) {
        (true, _) => "partial text scan without observed collisions",
        (_, 0) => "no exact text match in searched sources",
        _ => "few exact text matches without observed collisions",
    };
    let truncated = incomplete || hits.len() > limit;
    hits.truncate(limit);
    Ok(Plan::Lexical(
        json!({"strategy":"lexical","task":task,"name":name,"reason":reason,
        "ambiguity":"unknown","evidence":"inferred","basis":"Exact spellings may include comments, strings and unrelated symbols. Aliases may be missing.",
        "item_kind":"text","items":hits,"truncated":truncated,"scan_incomplete":incomplete}),
    ))
}

pub(crate) fn graph_result(graph: &graph::Graph, q: &Value, reason: &str) -> Result<Value> {
    let task = strv(q, "task");
    let name = strv(q, "name");
    let limit = q["limit"].as_u64().unwrap_or(40) as usize;
    let read = |op| graph.query(&json!({"op":op,"name":name,"file":q["file"]}), limit);
    let mut defs = read("definitions")?;
    let ambiguity = match defs["items"].as_array().unwrap().len() {
        0 => "unresolved",
        1 if defs["truncated"] == false => "one indexed definition",
        _ => "multiple definitions",
    };
    let mut result = if q["op"] == "find" {
        graph.find(q, defs, limit)?
    } else {
        let (kind, mut result) = match task {
            "locate" if ambiguity != "unresolved" => ("definition", defs.take()),
            "impact" => ("impact", read("impact")?),
            _ => ("reference", read("references")?),
        };
        result["item_kind"] = json!(kind);
        if kind != "definition" {
            result["truncated"] = json!(result["truncated"] == true || defs["truncated"] == true);
            result["definitions"] = defs["items"].take();
        }
        if task != "impact" && (task != "locate" || q["verify_lsp"] == true) {
            let calls = read("callers")?;
            result["truncated"] = json!(result["truncated"] == true || calls["truncated"] == true);
            result["calls"] = calls;
        }
        result
    };
    // Deeply nested syntax can hide references even when every row fits.
    let mut coverage = graph.rows("coverage", "", None, limit + 1)?;
    if !coverage.is_empty() {
        result["incomplete"] = json!(true);
        result["coverage_truncated"] = json!(coverage.len() > limit);
        coverage.truncate(limit);
        result["partial_extraction"] = Value::Array(coverage);
    }
    result["ambiguity"] = json!(ambiguity);
    result["strategy"] = json!("graph");
    result["reason"] = json!(reason);
    result["task"] = json!(task);
    result["name"] = json!(name);
    Ok(result)
}

pub fn render(result: &Value) -> String {
    use std::fmt::Write;
    let mut out = format!(
        "{} {} · {} · {}\n{} · {}",
        strv(result, "task"),
        strv(result, "name"),
        strv(result, "strategy"),
        strv(result, "reason"),
        strv(result, "ambiguity"),
        strv(result, "basis")
    );
    for (kind, rows) in [
        ("definition", &result["definitions"]),
        (strv(result, "item_kind"), &result["items"]),
        ("caller", &result["calls"]["items"]),
    ] {
        for row in rows.as_array().into_iter().flatten() {
            let _ = write!(
                out,
                "\n[{kind}] {}:{}:{} {}",
                strv(row, "path"),
                row["line"],
                row["column"],
                strv(row, "name")
            );
            for key in ["owner", "match"] {
                if let Some(value) = row[key].as_str() {
                    let _ = write!(out, " {value}");
                }
            }
            if let Some(check) = row.get("verification") {
                let _ = write!(out, "\n  LSP {check}");
            }
        }
    }
    if let Some(coverage) = result["partial_extraction"].as_array() {
        out.push_str("\nIncomplete parser coverage");
        for site in coverage {
            let _ = write!(
                out,
                "\n  {}:{} {}",
                strv(site, "path"),
                site["line"],
                strv(site, "detail")
            );
        }
        if result["coverage_truncated"] == true {
            out.push_str("\n... more coverage gaps");
        }
    }
    if result["truncated"] == true {
        out.push_str("\n... truncated");
    }
    if let Some(skipped) = result.get("skipped") {
        let _ = write!(out, "\nskipped {skipped}");
    }
    out
}
