//! Ask a language server about the one unresolved call that matters most,
//! then repeat the walk with the answer. Everything else stays inferred.
use super::*;

/// Project declaration named by a definition result.
fn declaration(root: &Path, reply: &Value) -> Option<Value> {
    let result = &reply["result"];
    let row = match result {
        Value::Array(rows) if rows.len() == 1 => &rows[0],
        Value::Object(_) => result,
        _ => return None,
    };
    let uri = row["uri"].as_str().or(row["targetUri"].as_str())?;
    let start = [&row["targetSelectionRange"], &row["range"]]
        .into_iter()
        .find(|r| r.is_object())
        .map(|r| &r["start"])?;
    let file = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    let path = file.canonicalize().ok()?;
    let relative = path.strip_prefix(root).ok()?.to_str()?;
    let text = fs::read_to_string(&path).ok()?;
    let line = start["line"].as_u64()? as usize;
    let source = text.split('\n').nth(line)?;
    let mut left = start["character"].as_u64()? as usize;
    let mut column = 1;
    for c in source.chars() {
        if left == 0 {
            break;
        }
        left = left.checked_sub(c.len_utf16())?;
        column += c.len_utf8();
    }
    Some(json!({"path":relative,"line":line + 1,"column":column}))
}

pub(crate) fn verify(
    ledger: &Ledger,
    c: &mut rusqlite::Connection,
    root: &Path,
    modules: &[languages::Language],
    q: &Value,
    status: &Value,
    result: &mut Value,
) -> Result<()> {
    let Some(mut site) = result.get("open_edge").cloned() else {
        result["verification"] = json!({"status":"nothing to verify"});
        return Ok(());
    };
    graph::verify_site(ledger, root, modules, q, &mut site);
    let reply = site["verification"].take();
    let mut report = json!({"site":loc(&site),"call":site["detail"]});
    if reply.get("unavailable").is_some() {
        report["status"] = json!("unavailable");
        report["reason"] = reply["unavailable"].clone();
        result["verification"] = report;
        return Ok(());
    }
    report["server"] = reply["server"].clone();
    report["version"] = reply["version"].clone();
    let Some(to) = declaration(root, &reply) else {
        report["status"] = json!("no single project declaration");
        result["verification"] = report;
        return Ok(());
    };
    // The server read the live files. Accept it only for the same snapshot.
    let tx = c.transaction()?;
    let (fresh, paths) = index::refresh(ledger, &tx, root, modules, "handle", false)?;
    if fresh["generation"] != status["generation"] {
        report["status"] = json!("sources changed during verification");
        result["verification"] = report;
        return Ok(());
    }
    let current = root.join(".astlynx.json");
    let path = if current.try_exists()? {
        current
    } else {
        root.join(".semledger.json")
    };
    let graph = graph::Graph {
        row_time: Default::default(),
        modules,
        paths,
        c: &tx,
        root: root.to_str().context("invalid path")?,
        config: read_json(&path, json!({}))?,
    };
    let mut next = q.clone();
    next["edge"] = json!({"from":loc(&site),"to":to});
    let limit = q["limit"].as_u64().unwrap_or(12).clamp(1, 500) as usize;
    let mut card = graph.query(&next, limit)?;
    tx.commit()?;
    let applied = card.as_object_mut().unwrap().remove("edge_applied") == Some(json!(true));
    report["status"] = json!(if applied {
        "resolved by the language server"
    } else {
        "the definition has no body to follow"
    });
    report["definition"] = to;
    card["verification"] = report;
    if let Some(skipped) = result.get("skipped") {
        card["skipped"] = skipped.clone();
        card["incomplete"] = json!(true);
    }
    *result = card;
    Ok(())
}
