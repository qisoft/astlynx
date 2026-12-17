//! Assemble a single task page from one graph snapshot. Keep the existing
//! route response and the individual graph queries independent of this view.
use super::*;

const WINDOW: usize = 4096;

type Site = (String, u64, u64);

fn site(row: &Value) -> Site {
    (
        strv(row, "path").into(),
        row["line"].as_u64().unwrap(),
        row["column"].as_u64().unwrap(),
    )
}

// Call facts start at the receiver, identifier facts at the final name.
// Compare byte positions, including repeated calls on one source line.
fn callee(row: &Value) -> Site {
    let (path, line, column) = site(row);
    let expr = strv(row, "detail");
    let prefix = expr
        .strip_suffix(strv(row, "name"))
        .filter(|s| s.trim_end().ends_with(['.', ':', '?']))
        .unwrap_or("");
    let (extra, offset) = match prefix.rsplit_once('\n') {
        Some((_, tail)) => (prefix.matches('\n').count() as u64, 1 + tail.len() as u64),
        None => (0, column + prefix.len() as u64),
    };
    (path, line + extra, offset)
}

impl Graph<'_> {
    // A reference alone has no binding. For a selected definition, only
    // include spellings in its own file or a matching named importer.
    fn imports_from(
        &self,
        path: &str,
        name: &str,
        source: &str,
        limited: &mut bool,
    ) -> Result<bool> {
        if path == source {
            return Ok(true);
        }
        let scope = Some((path, ""));
        let aliases = self.rows("alias", "", scope, 65)?;
        let imports = self.rows("package", "", scope, 65)?;
        let exports = self.rows("reexport", "", scope, 65)?;
        *limited |= aliases.len() > 64 || imports.len() > 64 || exports.len() > 64;
        let binding = json!({"path":path,"name":name});
        let matches = |module: &str| -> Result<bool> {
            Ok(self
                .local_import(&binding, module, &mut BTreeSet::new())?
                .is_some_and(|(file, original)| file == source && original == name))
        };
        for import in imports.iter().take(64) {
            let original = aliases
                .iter()
                .find(|a| a["line"] == import["line"] && a["column"] == import["column"])
                .map_or_else(|| strv(import, "name"), |a| strv(a, "detail"));
            if original == name && matches(strv(import, "detail"))? {
                return Ok(true);
            }
        }
        // Re-export facts encode the original spelling and module together.
        for export in exports.iter().take(64) {
            if let Some((original, module)) = strv(export, "detail").split_once(':') {
                if original == name && !module.is_empty() && matches(module)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn other_references(
        &self,
        name: &str,
        source: Option<&str>,
        limit: usize,
        mut seen: BTreeSet<Site>,
        truncated: &mut bool,
    ) -> Result<Vec<Value>> {
        let mut refs_out = vec![];
        // Keep unresolved external calls as weak spelling evidence in
        // unscoped searches. Resolved sites are already present in seen.
        for kind in ["calls", "imported"] {
            if kind == "imported" && source.is_none() {
                continue;
            }
            let rows = self.rows(kind, name, None, WINDOW + 1)?;
            *truncated |= rows.len() > WINDOW;
            seen.extend(rows.iter().take(WINDOW).map(callee));
        }
        let refs = self.rows("references", name, None, WINDOW + 1)?;
        *truncated |= refs.len() > WINDOW;
        let mut files = 0;
        let mut current = String::new();
        let mut include = false;
        for mut row in refs.into_iter().take(WINDOW) {
            if !seen.insert(site(&row)) {
                continue;
            }
            if let Some(source) = source {
                let path = strv(&row, "path");
                // Graph rows arrive in path order.
                if path != current {
                    if files == 128 {
                        *truncated = true;
                        break;
                    }
                    files += 1;
                    current = path.to_owned();
                    include = self.imports_from(path, name, source, truncated)?;
                }
                if !include {
                    continue;
                }
            }
            if refs_out.len() == limit {
                *truncated = true;
                break;
            }
            row["kind"] = json!("reference");
            row["match"] = json!("spelling");
            refs_out.push(row);
        }
        Ok(refs_out)
    }

    pub(crate) fn find(&self, q: &Value, mut defs: Value, limit: usize) -> Result<Value> {
        let name = strv(q, "name");
        let task = strv(q, "task");
        let mut items = std::mem::take(defs["items"].as_array_mut().unwrap());
        let mut truncated = defs["truncated"] == true;
        let scoped = q.get("file").is_some();
        let mut warnings = vec![];
        if items.is_empty() {
            warnings.push("No indexed definition in scope.");
        } else if items.len() > 1 || truncated {
            warnings.push(if scoped {
                "Multiple definitions in this file. Check overloads and shadowing."
            } else {
                "Multiple definitions. Select a source file with --from."
            });
        }
        if task == "rename" {
            warnings
                .push("Discovery only. Verify bindings and preserve local aliases. Use rename by name for a preview, then apply the approved token.");
        }
        let mut seen = BTreeSet::new();
        items.retain(|d| seen.insert(site(d)));
        for row in &mut items {
            row["kind"] = json!("definition");
            row["match"] = json!("declaration");
            row.as_object_mut().unwrap().remove("detail");
        }
        let source = items
            .first()
            .filter(|_| scoped)
            .map(|d| strv(d, "path").to_owned());
        if task != "locate" && (!scoped || source.is_some()) {
            let impact = task == "impact";
            let op = if impact { "impact" } else { "callers" };
            let mut calls = self.query(&json!({"op":op,"name":name,"file":q["file"]}), limit)?;
            truncated |= calls["truncated"] == true;
            let originals = self.rows("injected_call", "", None, WINDOW + 1)?;
            truncated |= originals.len() > WINDOW;
            let originals: std::collections::BTreeMap<_, _> = originals
                .iter()
                .take(WINDOW)
                .map(|row| (site(row), row))
                .collect();
            for mut call in calls["items"].as_array_mut().unwrap().drain(..) {
                let original = originals.get(&site(&call)).copied().unwrap_or(&call);
                let (path, line, column) = callee(original);
                let spelling = strv(original, "detail")
                    .rsplit(['.', ':', '?'])
                    .next()
                    .unwrap()
                    .trim()
                    .to_owned();
                if !seen.insert((path, line, column)) {
                    continue;
                }
                call["line"] = json!(line);
                call["column"] = json!(column);
                call["kind"] = json!(if impact { "impact" } else { "call" });
                if let Some(target) = call.get_mut("target") {
                    *target = json!({"path":target["path"],"line":target["line"],"column":target["column"]});
                }
                // Coordinates now point at the callee, even across a newline.
                call["detail"] = json!(spelling);
                items.push(call);
            }
            if !impact {
                items.extend(self.other_references(
                    name,
                    source.as_deref(),
                    limit,
                    seen,
                    &mut truncated,
                )?);
            }
        }
        if items.iter().any(|row| row["match"] == "name") {
            warnings.push("Name-only calls may target unrelated definitions.");
        }
        let mut result = json!({"items":items, "warnings":warnings, "truncated":truncated,
            "evidence":"inferred", "basis":"Syntax candidates. Bindings and dynamic uses may be incomplete."});
        context::attach(self, &mut result, context::Mode::Radius(0))?;
        let items = result["items"].as_array_mut().unwrap();
        items.iter_mut().for_each(annotate_snippet);
        items.sort_by_key(|row| match strv(row, "kind") {
            "callback" => 1,
            "reference" => 2,
            _ => 0,
        });
        Ok(result)
    }
}

fn annotate_snippet(row: &mut Value) {
    if let Some(line) = row["context"]["lines"][0].as_str() {
        let offset = row["column"].as_u64().unwrap() as usize - 1;
        // The graph also models callbacks such as array.map(save).
        // A visible argument delimiter distinguishes these from save().
        let callback = row["kind"] == "call"
            && line
                .get(offset..)
                .and_then(|s| s.strip_prefix(strv(row, "detail")))
                .is_some_and(|tail| tail.trim_start().starts_with([',', ')']));
        let clipped = line.trim().chars().count() > 180;
        let excerpt = if clipped {
            let prefix = line.get(..offset).unwrap_or_default().chars().count();
            line.chars()
                .skip(prefix.saturating_sub(60))
                .take(180)
                .collect::<String>()
        } else {
            line.trim().to_owned()
        };
        if callback {
            row["kind"] = json!("callback");
        }
        row["context"]["lines"][0] = json!(excerpt);
        if clipped {
            row["context"]["clipped"] = json!(true);
        }
    }
}
