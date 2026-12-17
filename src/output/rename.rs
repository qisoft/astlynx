//! The approval token comes last and only follows a complete edit list.
//! Never fall back to printing the raw daemon reply (it can contain a token).
use super::{field, rows};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

fn edits(out: &mut String, v: &Value) -> Option<()> {
    let summary = &v["summary"];
    let files = summary["files"].as_array()?;
    let locations = v["review"]["locations"].as_object()?;
    let mut paths = BTreeSet::new();
    let mut total = 0;
    let width = summary["old_name"].as_str()?.encode_utf16().count();
    let def = &v["definition"];
    let mut definition_seen = v.get("definition").is_none();
    for file in files {
        let path = file["path"].as_str()?;
        let sites = locations.get(path)?.as_array()?;
        if path.is_empty()
            || !paths.insert(path)
            || sites.is_empty()
            || file["edits"] != sites.len()
        {
            return None;
        }
        write!(out, "\n{path:?}").unwrap();
        let mut previous = (0, 0);
        for site in sites {
            let (line, column) = site.as_str()?.split_once(':')?;
            let pos = (line.parse::<usize>().ok()?, column.parse::<usize>().ok()?);
            if pos.0 == 0
                || pos.1 == 0
                || pos <= previous
                || (pos.0 == previous.0 && pos.1 - previous.1 < width)
            {
                return None;
            }
            write!(out, " {}:{}", pos.0, pos.1).unwrap();
            definition_seen |=
                def["path"] == path && def["line"] == pos.0 && def["column"] == pos.1;
            previous = pos;
        }
        total += sites.len();
    }
    (definition_seen && total > 0 && summary["edits"] == total && locations.len() == files.len())
        .then_some(())
}

pub(crate) fn render(v: &Value) -> String {
    if let Some(errors) = v.get("unavailable") {
        return format!("Rename unavailable · unknown evidence {errors}");
    }
    if !v["summary"].is_object() {
        let mut out = String::from("Incomplete rename report. Restart Astlynx after upgrading.");
        if let Some(check) = v.get("verification") {
            write!(
                out,
                "\nmatches_plan={} {}",
                check["matches_plan"], check["failed"]
            )
            .unwrap();
        }
        return out;
    }
    let summary = &v["summary"];
    let old = field(summary, "old_name");
    let new = field(summary, "new_name");
    let mut out = format!(
        "{} → {} · edits={} files={} · pre-edit 1-based line:UTF-16 column",
        old.escape_debug(),
        new.escape_debug(),
        summary["edits"],
        rows(&summary["files"]).len()
    );
    if let Some(server) = v["server"].as_str() {
        write!(out, " · LSP {}", server.escape_debug()).unwrap();
    }
    for key in ["definition", "position"] {
        if let Some(site) = v.get(key) {
            write!(
                out,
                "\n{key} {:?}:{}:{}",
                field(site, "path"),
                site["line"],
                site["column"]
            )
            .unwrap();
        }
    }
    let complete = edits(&mut out, v).is_some()
        && old != new
        && ["old_name", "new_name"]
            .iter()
            .all(|key| summary[key].as_str().is_some_and(|s| !s.is_empty()))
        && v["truncated"] != true
        && v["incomplete"] != true;
    if !complete {
        out.push_str("\n! Incomplete edit list. Restart Astlynx after upgrading.");
    }
    if let Some(check) = v.get("verification") {
        write!(out, "\nWritten · matches_plan={}", check["matches_plan"]).unwrap();
        if check["matches_plan"] != true {
            write!(out, " {}", check["failed"]).unwrap();
        }
    }
    let scan = &v["residuals"];
    let hits = rows(&scan["hits"]);
    let mut counts = BTreeMap::new();
    for hit in hits {
        *counts.entry(field(hit, "context")).or_insert(0usize) += 1;
    }
    write!(
        out,
        "\nUnresolved references unknown · residuals={}",
        hits.len()
    )
    .unwrap();
    for (kind, n) in counts {
        write!(out, " {}={n}", kind.escape_debug()).unwrap();
    }
    if scan["truncated"] == true {
        write!(out, " truncated ({})", scan["limit"]).unwrap();
    }
    if scan["identifier_truncated"] == true {
        out.push_str(" identifier_truncated");
    }
    if scan["skipped"].as_u64().is_some_and(|n| n > 0) {
        write!(out, " skipped={}", scan["skipped"]).unwrap();
    }
    if let Some(skipped) = v.get("skipped") {
        write!(out, "\nIndex skipped {skipped}").unwrap();
    }
    for warning in rows(&v["warnings"]).iter().filter_map(Value::as_str) {
        write!(out, "\n! {}", warning.escape_debug()).unwrap();
    }
    if let Some(token) = v["token"]
        .as_str()
        .filter(|_| complete && v.get("verification").is_none())
    {
        write!(out, "\nToken: {token}").unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incomplete_or_malformed_review_never_reveals_approval() {
        let v = json!({
            "summary":{"old_name":"old","new_name":"next","edits":2,
                "files":[{"path":"a.ts","edits":1},{"path":"b.ts","edits":1}]},
            "review":{"locations":{"a.ts":["1:2"],"b.ts":["2:4"]}},
            "definition":{"path":"a.ts","line":1,"column":2},
            "warnings":["Review manually."],"skipped":["c.ts"],
            "residuals":{"hits":[],"skipped":0},"token":"SECRET",
            "result":{"changes":"RAW"}
        });
        let full = render(&v);
        assert!(full.contains("SECRET") && full.contains("c.ts") && !full.contains("RAW"));
        let mut overlap = v.clone();
        overlap["summary"]["edits"] = json!(3);
        overlap["summary"]["files"][0]["edits"] = json!(2);
        overlap["review"]["locations"]["a.ts"] = json!(["1:2", "1:3"]);
        assert!(!render(&overlap).contains("SECRET"));
        for (pointer, value) in [
            ("/definition/column", json!(5)),
            ("/review", Value::Null),
            ("/review/locations/b.ts", json!([])),
            ("/review/locations/a.ts/0", json!("1:0")),
            ("/summary/files/1/path", json!("a.ts")),
            ("/summary/files/0/edits", json!(2)),
            ("/summary/edits", json!(3)),
            ("/summary/new_name", Value::Null),
        ] {
            let mut broken = v.clone();
            *broken.pointer_mut(pointer).unwrap() = value;
            let out = render(&broken);
            assert!(out.contains("Incomplete") && out.contains("Review manually."));
            assert!(!out.contains("SECRET") && !out.contains("RAW"), "{out}");
        }
    }
}
