//! Compare a saved card with the declaration after an edit. Facts are
//! recomputed on both sides of the current generation. Nothing is written.
use super::*;
use std::collections::BTreeMap;

const FACTS: &[&str] = &["inputs", "sequence", "uses", "properties", "signature"];

const FACT: usize = 240;
/// Length of a fact in a snapshot that has no room for longer ones.
const BRIEF: usize = 40;
/// Bytes of a snapshot with facts of full length. A handle holds the card too.
const ROOM: usize = 48 << 10;
/// Between the failing step and one of the steps before it.
const FAILS: &str = " fails after ";

/// Fields that name storage. All others quote the code.
const PLACED: &[&str] = &["resource", "identity", "varies_with", "may_vary_with"];

fn plain(row: &Value, keys: &[&str]) -> String {
    let mut parts = vec![];
    for key in keys {
        let text = match &row[*key] {
            Value::Null => continue,
            Value::String(s) => s.clone(),
            other => format!("{key}={other}"),
        };
        parts.push(match PLACED.contains(key) {
            true => unplaced(&text),
            false => text,
        });
    }
    parts.join(" ")
}

/// Storage names carry the position of their declaration. Drop it.
fn unplaced(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find([':', '^']) {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
        let line = digits(&after[1..]);
        let tail = &after[1 + line..];
        let column = tail.strip_prefix(':').map_or(0, digits);
        if line > 0 && column > 0 {
            rest = &tail[1 + column..];
        } else {
            out.push_str(&after[..1]);
            rest = &after[1..];
        }
    }
    out + rest
}

/// A long fact keeps its beginning and a mark of the whole.
fn short(text: String) -> String {
    clipped(text, FACT)
}

/// Keep every fact comparable with shorter texts. The result depends on the
/// facts alone, so two snapshots can still be compared.
fn brief(snapshot: &mut Value) {
    let all = snapshot.as_object_mut().into_iter().flatten();
    for (key, facts) in all.filter(|(key, _)| *key != "gaps") {
        let Some(facts) = facts.as_array_mut() else {
            continue;
        };
        let mut texts: Vec<String> = facts
            .iter()
            .filter_map(|f| f.as_str().map(str::to_owned))
            .collect();
        if key == "after_failure" {
            // One line for each failure instead of one for each pair.
            let step = |text: &str| text.split(FAILS).next().unwrap_or(text).to_owned();
            let mut steps: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for text in texts {
                steps.entry(step(&text)).or_default().push(text);
            }
            texts = steps.into_values().map(|all| all.join("\n")).collect();
        }
        *facts = texts
            .into_iter()
            .map(|t| json!(clipped(t, BRIEF)))
            .collect();
    }
    snapshot["brief"] = json!(true);
}

fn clipped(text: String, limit: usize) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if text.chars().count() <= limit {
        return text;
    }
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    let start: String = text.chars().take(limit).collect();
    format!("{start}… #{:08x}", hash.finish() as u32)
}

/// Entries of `b` that keep their place relative to `a`, as pairs of indexes.
fn common(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let mut best = vec![vec![0u16; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            best[i][j] = if a[i] == b[j] {
                best[i + 1][j + 1] + 1
            } else {
                best[i + 1][j].max(best[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            out.push((i, j));
            (i, j) = (i + 1, j + 1);
        } else if best[i + 1][j] >= best[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// Entries that exist on both sides but changed their order.
fn moved(a: &[String], b: &[String]) -> Vec<String> {
    let kept: BTreeSet<_> = common(a, b).into_iter().map(|(_, j)| j).collect();
    let mut free = a.to_vec();
    for (i, _) in common(a, b).iter().rev() {
        free.remove(*i);
    }
    b.iter()
        .enumerate()
        .filter(|(j, v)| {
            let known = free
                .iter()
                .position(|x| x == *v)
                .filter(|_| !kept.contains(j));
            known.map(|i| free.swap_remove(i)).is_some()
        })
        .map(|(_, v)| v.clone())
        .collect()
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
            narrow: true,
            edge: None,
        };
        let known = self.parsed(d) && flow::card::card(self, d, &fields, &options, &mut card)?;
        let list = |key: &str, columns: &[&str]| -> Vec<String> {
            card[key]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    let mut r = r.clone();
                    if r["transaction"].is_string() {
                        // It is named by its line.
                        r["transaction"] = json!(true);
                    }
                    let r = &r;
                    let mut text = plain(r, columns);
                    if key == "sequence" || key == "uses" {
                        let site = r.get("site").unwrap_or(r);
                        text = format!("{} {text}", strv(site, "path"));
                    }
                    short(text)
                })
                .collect()
        };
        // Who can change an input counts, not the line it does so on.
        let others = |row: &Value, key: &str| {
            let all = row[key].as_array().into_iter().flatten();
            let all: BTreeSet<_> = all
                .map(|r| plain(r, &["path", "owner", "access"]))
                .collect();
            match all.is_empty() {
                true => String::new(),
                false => format!(" {key}: {}", all.into_iter().collect::<Vec<_>>().join(", ")),
            }
        };
        let rows = card["inputs"]["items"].as_array().into_iter().flatten();
        let inputs: Vec<_> = rows
            .map(|r| {
                let text = plain(r, &["name", "scope", "stable", "reason"]);
                short(text + &others(r, "writers") + &others(r, "escapes"))
            })
            .collect();
        let kinds: Vec<_> = card["effect_kinds"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| plain(r, &["kind", "scope", "at_least", "at_most"]))
            .collect();
        let mut properties: Vec<_> = card["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, p)| {
                short(format!(
                    "{name} {}",
                    plain(p, &["evidence", "risk", "declared"])
                ))
            })
            .collect();
        let conflicts = card["possible_conflicts"].as_array().into_iter().flatten();
        properties
            .extend(conflicts.map(|c| format!("possible conflict {}", c.as_str().unwrap_or(""))));
        // A value that is read before a suspension and written after it.
        let races = card["state_across_await"].as_array().into_iter().flatten();
        let races: Vec<_> = races
            .map(|r| {
                let again = match r["read_again"].is_object() {
                    true => ", read again in between",
                    false => "",
                };
                let name = unplaced(strv(r, "resource"));
                format!("{name} read before an await and written after it{again}")
            })
            .collect();
        // What each failure can leave behind.
        let named: BTreeMap<_, _> = card["sequence"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| (r["step"].as_u64(), plain(r, &["kind", "owner", "expr"])))
            .collect();
        let name = |step: &Value| named.get(&step.as_u64()).cloned().unwrap_or_default();
        let failures = card["after_failure"]["items"].as_array().into_iter();
        let failures: Vec<_> = failures
            .flatten()
            .flat_map(|f| {
                let left = f["after"].as_array().into_iter().flatten();
                left.map(|d| {
                    let how = plain(d, &["certain", "why", "may_roll_back"]);
                    short(format!(
                        "{}{FAILS}{} {how}",
                        name(&f["step"]),
                        name(&d["step"])
                    ))
                })
            })
            .collect();
        let seen = card["dependencies_seen"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // What this analysis could not see may have changed unnoticed.
        let mut gaps: BTreeSet<String> = BTreeSet::new();
        if !known {
            gaps.insert("the body was not analyzed".into());
        }
        if card["truncated"] == true || card["incomplete"] == true {
            gaps.insert("the analysis was incomplete".into());
        }
        if self.partial(strv(d, "path"))? {
            gaps.insert("the file was not extracted completely".into());
        }
        for key in FACTS.iter().chain(&["after_failure"]) {
            if card[*key]["more"] == true || card[*key]["same_name_unresolved"].as_u64() > Some(0) {
                gaps.insert(format!("{key} were not listed completely"));
            }
        }
        let files = self.blobs(
            seen.iter()
                .filter_map(Value::as_str)
                .chain([strv(d, "path")]),
        )?;
        let mut out = json!({
            "known":known,
            "gaps":gaps,
            "holder":self.holder_of(d)?,
            "signature":d["detail"],
            "effects":kinds,
            "sequence":list("sequence",&["kind","owner","expr","certain","repeats","condition","timing","caught",
                "scope","resource","method","url","identity","varies_with","may_vary_with","transaction","via","arguments"]),
            "inputs":inputs,
            "properties":properties,
            "state":races,
            "after_failure":failures,
            "uses":list("uses",&["owner","access","via"]),
            "files":files,
        });
        if serde_json::to_string(&out)?.len() > ROOM {
            brief(&mut out);
        }
        Ok(out)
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
        // The same search as for a first look, narrowed to the old owner.
        let named = q.get("name").is_some();
        let how = if named {
            "explicit target"
        } else {
            "same file, owner and name"
        };
        let search = if named {
            q.clone()
        } else {
            json!({"name":saved["name"],"owner":before["holder"]})
        };
        let file = file.or_else(|| (!named).then(|| strv(saved, "path").to_owned()));
        let (mut rows, _, more) = self.declarations(&search, file.as_deref(), false)?;
        merged(&mut rows);
        if more && rows.len() == 1 {
            // Another candidate may be outside of the search window.
            rows.extend(rows.clone());
        }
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
        let mut after = self.snapshot(d)?;
        let mut before = before.clone();
        match (before["brief"] == true, after["brief"] == true) {
            (true, false) => brief(&mut after),
            (false, true) => brief(&mut before),
            _ => {}
        }
        let before = &before;
        let gaps: BTreeSet<_> = [("before", before), ("after", &after)]
            .iter()
            .flat_map(|(side, v)| {
                let all = v["gaps"].as_array().cloned().unwrap_or_default();
                all.into_iter()
                    .filter_map(move |g| Some(format!("{side}: {}", g.as_str()?)))
            })
            .collect();
        if !gaps.is_empty() {
            v["incomplete"] = json!(true);
            v["gaps"] = json!(gaps);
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
        for key in [
            "effects",
            "properties",
            "state",
            "sequence",
            "after_failure",
            "inputs",
            "uses",
        ] {
            let (a, b) = (list(before, key), list(&after, key));
            let (removed, added) = (difference(&a, &b), difference(&b, &a));
            // The order of steps decides what a failure leaves behind.
            let moved = if key == "sequence" {
                moved(&a, &b)
            } else {
                vec![]
            };
            if removed.is_empty() && added.is_empty() && moved.is_empty() {
                continue;
            }
            if [&removed, &added, &moved].iter().any(|l| l.len() > limit) {
                v["output_limited"] = json!(true);
            }
            changed[key] = json!({
                "removed":removed.iter().take(limit).collect::<Vec<_>>(),
                "added":added.iter().take(limit).collect::<Vec<_>>(),
                "removed_count":removed.len(),"added_count":added.len(),
            });
            if !moved.is_empty() {
                changed[key]["moved_count"] = json!(moved.len());
                changed[key]["moved"] = json!(moved.iter().take(limit).collect::<Vec<_>>());
            }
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
