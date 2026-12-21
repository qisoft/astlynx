//! Compare a saved card with the declaration after an edit. Facts are
//! recomputed on both sides of the current generation. Nothing is written.
use super::*;
use std::collections::BTreeMap;

const FACTS: &[&str] = &["inputs", "sequence", "uses", "properties", "signature"];

fn plain(row: &Value, keys: &[&str]) -> String {
    let mut parts = vec![];
    for key in keys {
        match &row[*key] {
            Value::Null => {}
            Value::String(s) => parts.push(s.clone()),
            other => parts.push(format!("{key}={other}")),
        }
    }
    parts.join(" ")
}

fn difference(a: &[String], b: &[String]) -> Vec<String> {
    let mut left = b.to_vec();
    a.iter()
        .filter(|v| match left.iter().position(|x| x == *v) {
            Some(i) => {
                left.swap_remove(i);
                false
            }
            None => true,
        })
        .cloned()
        .collect()
}

impl graph::Graph<'_> {
    fn blobs<'v>(
        &self,
        files: impl Iterator<Item = &'v str>,
    ) -> Result<BTreeMap<String, Option<String>>> {
        let mut stmt = self
            .c
            .prepare_cached("SELECT blob FROM files WHERE root=? AND path=?")?;
        files
            .map(|f| {
                let blob = stmt.query_row([self.root, f], |r| r.get(0)).optional()?;
                Ok((f.to_owned(), blob))
            })
            .collect()
    }

    /// Facts without line numbers. Moving a declaration changes nothing here.
    pub(super) fn snapshot(&self, d: &Value) -> Result<Value> {
        let mut card = json!({});
        let fields = FACTS.iter().copied().collect();
        let options = flow::card::Options {
            limit: 200,
            edge: None,
        };
        let known = self.parsed(d) && flow::card::card(self, d, &fields, &options, &mut card)?;
        let list = |key: &str, columns: &[&str]| -> Vec<String> {
            card[key]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    let mut text = plain(r, columns);
                    if key == "sequence" || key == "uses" {
                        let site = r.get("site").unwrap_or(r);
                        text = format!("{} {text}", strv(site, "path"));
                    }
                    text.chars().take(240).collect()
                })
                .collect()
        };
        let kinds: Vec<_> = card["effect_kinds"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| plain(r, &["kind", "scope", "at_least", "at_most"]))
            .collect();
        let seen = card["dependencies_seen"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let files = self.blobs(
            seen.iter()
                .filter_map(Value::as_str)
                .chain([strv(d, "path")]),
        )?;
        Ok(json!({
            "known":known,
            "holder":self.holder(d)?,
            "signature":d["detail"],
            "effects":kinds,
            "sequence":list("sequence",&["kind","owner","expr","certain","repeats","condition","timing","caught"]),
            "inputs":list("inputs",&["name","scope","stable","reason"]),
            "uses":list("uses",&["owner","access","via"]),
            "files":files,
        }))
    }

    pub(crate) fn compare(
        &self,
        q: &Value,
        file: Option<String>,
        saved: &Value,
        limit: usize,
    ) -> Result<Value> {
        let before = &saved["snapshot"];
        ensure!(
            before.is_object(),
            "this handle has no snapshot; save an inspect card with save_result first"
        );
        let mut v = json!({"name":saved["name"],"op":"compare","evidence":"inferred","incomplete":false,
            "output_limited":false,"before":loc(saved)});
        let named = q.get("name").is_some();
        let holder = strv(before, "holder");
        let (mut rows, how) = if named {
            let (rows, _, _) = self.declarations(q, file.as_deref(), false)?;
            (rows, "explicit target")
        } else {
            let mut rows = self.rows(
                "definitions",
                strv(saved, "name"),
                Some((strv(saved, "path"), "")),
                65,
            )?;
            let mut kept = vec![];
            for row in rows.drain(..) {
                if self.holder(&row)? == holder {
                    kept.push(row);
                }
            }
            (kept, "same file, owner and name")
        };
        if rows.len() != 1 {
            // Choosing for the caller could hide a deleted or replaced symbol.
            let status = if rows.is_empty() {
                rows = self.rows("definitions", strv(saved, "name"), None, limit + 1)?;
                "missing"
            } else {
                "ambiguous"
            };
            v["rebinding"] = json!({"status":status,"reason":"pass name, file and line to compare with a chosen declaration"});
            v["status"] = json!("unbound");
            v["incomplete"] = json!(true);
            let more = rows.len() > limit;
            let rows = rows.iter().map(loc).collect();
            section(&mut v, "candidates", rows, more, limit);
            return Ok(v);
        }
        let d = &rows[0];
        v["status"] = json!("compared");
        v["location"] = loc(d);
        v["rebinding"] = json!({"status":"bound","by":how,"moved":loc(d)!=loc(saved)});
        let after = self.snapshot(d)?;
        if before["known"] != true || after["known"] != true {
            v["incomplete"] = json!(true);
        }
        let mut changed = json!({});
        if before["signature"] != after["signature"] {
            changed["signature"] = json!({"before":before["signature"],"after":after["signature"]});
        }
        let list = |v: &Value, key: &str| -> Vec<String> {
            v[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        };
        for key in ["effects", "sequence", "inputs", "uses"] {
            let (a, b) = (list(before, key), list(&after, key));
            let (removed, added) = (difference(&a, &b), difference(&b, &a));
            if removed.is_empty() && added.is_empty() {
                continue;
            }
            if removed.len() > limit || added.len() > limit {
                v["output_limited"] = json!(true);
            }
            changed[key] = json!({
                "removed":removed.iter().take(limit).collect::<Vec<_>>(),
                "added":added.iter().take(limit).collect::<Vec<_>>(),
                "removed_count":removed.len(),"added_count":added.len(),
            });
        }
        v["changed"] = changed;
        let old = before["files"].as_object().cloned().unwrap_or_default();
        let now = self.blobs(old.keys().map(String::as_str))?;
        let stale: Vec<_> = now
            .iter()
            .filter(|(path, blob)| old[*path] != json!(blob))
            .map(|(path, _)| path.clone())
            .collect();
        v["changed_dependencies"] = json!(stale);
        let (tests, more) = self.tests(d)?;
        section(&mut v, "tests", tests, more, limit);
        Ok(v)
    }
}
