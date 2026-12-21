//! Query-local resolution shared by forward and reverse traversal.
use super::*;
use std::{collections::HashMap, rc::Rc};

const WINDOW: usize = 4096;

fn directory(root: &str, value: &Value) -> Result<String> {
    use std::path::Component;
    let raw = value
        .as_str()
        .context("scope requires a relative directory")?;
    let path = Path::new(raw);
    ensure!(
        !raw.is_empty()
            && !raw.contains(['\\', ':'])
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "scope must be a relative directory without parent components"
    );
    let full = Path::new(root).join(path);
    let canonical = full.canonicalize().context("invalid scope")?;
    ensure!(
        canonical == full && canonical.is_dir(),
        "scope must be a project directory without symlinks"
    );
    let relative = canonical
        .strip_prefix(root)?
        .to_str()
        .context("invalid scope")?;
    Ok(if relative.is_empty() {
        String::new()
    } else {
        format!("{relative}/")
    })
}

fn follows(site: &Value) -> bool {
    matches!(strv(site, "match"), "import" | "local" | "receiver")
}

// The owner of a call is the exact name@line:column of its containing
// declaration. Keep the path too: blobs (and positions) can be shared.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct Id(String, String);

impl Id {
    fn definition(d: &Value) -> Self {
        Self(strv(d, "path").into(), key(d))
    }
    fn caller(site: &Value) -> Self {
        Self(strv(site, "path").into(), strv(site, "owner").into())
    }
    fn name(&self) -> &str {
        self.1.rsplit_once('@').map_or(&self.1, |(name, _)| name)
    }
}

pub(crate) struct Edges<'g, 'db> {
    graph: &'g Graph<'db>,
    definitions: HashMap<String, Rc<Vec<Value>>>,
    this_targets: HashMap<String, HashMap<Id, String>>,
    incomplete: BTreeSet<String>,
    directory: Option<String>,
    depth: Option<u64>,
    remaining: usize,
    truncated: bool,
}

impl<'g, 'db> Edges<'g, 'db> {
    pub(crate) fn new(graph: &'g Graph<'db>) -> Self {
        Self {
            graph,
            definitions: HashMap::new(),
            this_targets: HashMap::new(),
            incomplete: BTreeSet::new(),
            directory: None,
            depth: None,
            remaining: 32_768,
            truncated: false,
        }
    }

    fn scan(&mut self, kind: &str, name: &str, scope: Option<(&str, &str)>) -> Result<Vec<Value>> {
        let n = WINDOW.min(self.remaining);
        // Restrict caller sites before the scan window. Definition lookups and
        // import resolution still see the entire project.
        let directory = match kind {
            "calls" | "imported" | "this_target" => self.directory.as_deref(),
            _ => None,
        };
        let mut rows = self.graph.rows_in(kind, name, scope, directory, n + 1)?;
        if rows.len() > n {
            self.truncated = true;
            if matches!(kind, "definitions" | "member") {
                self.incomplete.insert(name.to_owned());
            }
            rows.truncate(n);
        }
        self.remaining -= rows.len();
        Ok(rows)
    }

    fn definitions(&mut self, name: &str) -> Result<Rc<Vec<Value>>> {
        if let Some(defs) = self.definitions.get(name) {
            return Ok(defs.clone());
        }
        let mut defs = self.scan("definitions", name, None)?;
        // Some grammars (Rust impl blocks) declare methods outside the
        // definition of the receiver. Join by declaration position.
        let members: HashMap<_, _> = self
            .scan("member", name, None)?
            .into_iter()
            .map(|m| (Id::definition(&m), m["detail"].clone()))
            .collect();
        for d in &mut defs {
            if let Some(receiver) = members.get(&Id::definition(d)) {
                d["receiver"] = receiver.clone();
            }
        }
        let defs = Rc::new(defs);
        self.definitions.insert(name.into(), defs.clone());
        Ok(defs)
    }

    fn caller(&mut self, site: &Value) -> Result<Option<Value>> {
        let id = Id::caller(site);
        if !id.1.contains('@') || id.name().is_empty() {
            return Ok(None);
        }
        let definitions = self.definitions(id.name())?;
        if self.incomplete.contains(id.name()) {
            return Ok(None);
        }
        Ok(definitions
            .iter()
            .find(|d| Id::definition(d) == id)
            .cloned())
    }

    /// Annotate a call in either direction. A target is present only for a
    /// unique best candidate. File scope filters the result *after* binding.
    fn resolve(&mut self, site: &mut Value, imported: bool) -> Result<()> {
        site["match"] = json!("name");
        let destination = if imported {
            let Some((dest, original)) =
                self.graph
                    .local_import(site, &self.graph.module(site)?, &mut BTreeSet::new())?
            else {
                site["match"] = json!("unresolved-import");
                return Ok(());
            };
            site["name"] = json!(original);
            Some(dest)
        } else {
            None
        };
        let name = strv(site, "name");
        if name.is_empty() {
            return Ok(());
        }
        let path = strv(site, "path");
        let family = self.graph.family(path);
        let defs = self.definitions(name)?;
        // A partial definition set cannot establish uniqueness.
        if self.incomplete.contains(name) {
            return Ok(());
        }
        let mut options: Vec<_> = defs
            .iter()
            .filter(|d| self.graph.family(strv(d, "path")) == family)
            .collect();
        let expr = strv(site, "detail");
        let reason = if let Some(dest) = destination {
            options.retain(|d| d["path"] == dest && d["owner"] == "<module>");
            "import"
        } else if let Some((prefix, _)) = expr.rsplit_once(['.', ':']) {
            let receiver = prefix.trim_end_matches(':').trim();
            if family == Some("ecmascript") && matches!(receiver, "this" | "self" | "Self") {
                // In JS/TS, self and Self are ordinary (possibly shadowed) identifiers.
                if receiver != "this" {
                    return Ok(());
                }
                if !self.this_targets.contains_key(name) {
                    let targets = self
                        .scan("this_target", name, None)?
                        .into_iter()
                        .map(|r| (Id::definition(&r), strv(&r, "detail").to_owned()))
                        .collect();
                    self.this_targets.insert(name.to_owned(), targets);
                }
                let Some(target) = self.this_targets[name].get(&Id::definition(site)) else {
                    return Ok(());
                };
                options.retain(|d| d["path"] == path && key(d) == *target);
            } else if matches!(receiver, "self" | "this" | "Self") {
                let Some(caller) = self.caller(site)? else {
                    return Ok(());
                };
                options.retain(|d| {
                    let ty = strv(&caller, "receiver");
                    if ty.is_empty() {
                        d["path"] == path
                            && d["owner"] == caller["owner"]
                            && caller["owner"] != "<module>"
                    } else {
                        d["receiver"] == ty
                    }
                });
                if options.iter().any(|d| d["path"] == path) {
                    options.retain(|d| d["path"] == path);
                }
            } else {
                options.retain(|d| {
                    let owner = strv(d, "owner").split('@').next().unwrap();
                    let module = Path::new(strv(d, "path"))
                        .file_stem()
                        .and_then(|v| v.to_str());
                    d["receiver"] == receiver
                        || owner == receiver
                        || (expr.contains("::")
                            && module == Some(receiver)
                            && d["owner"] == "<module>"
                            && d.get("receiver").is_none())
                });
            }
            "receiver"
        } else {
            let enclosing = self.caller(site)?;
            options.retain(|d| {
                d.get("receiver").is_none()
                    && (d["owner"] == "<module>"
                        || (d["path"] == path
                            && (d["owner"] == site["owner"]
                                || enclosing.as_ref().is_some_and(|c| c["owner"] == d["owner"]))))
            });
            if options.iter().any(|d| d["path"] == path) {
                options.retain(|d| d["path"] == path);
                "local"
            } else {
                "unique"
            }
        };
        if let [target] = options.as_slice() {
            site["match"] = json!(reason);
            site["target"] = (*target).clone();
        }
        Ok(())
    }

    pub(crate) fn incoming(
        &mut self,
        name: &str,
        selected: &[Value],
        direct: bool,
    ) -> Result<Vec<Value>> {
        let ids: BTreeSet<_> = selected.iter().map(Id::definition).collect();
        let families: BTreeSet<_> = selected
            .iter()
            .map(|d| self.graph.family(strv(d, "path")))
            .collect();
        let mut rows = vec![];
        let (names, limited) = self.graph.imported_names(name)?;
        self.truncated |= limited;
        let lookups = names
            .iter()
            .map(|n| ("imported", n.as_str()))
            .chain([("calls", name)]);
        for (kind, lookup) in lookups {
            for mut site in self.scan(kind, lookup, None)? {
                if !families.is_empty()
                    && !families.contains(&self.graph.family(strv(&site, "path")))
                {
                    continue;
                }
                self.resolve(&mut site, kind == "imported")?;
                if let Some(target) = site.get("target") {
                    if !ids.contains(&Id::definition(target)) {
                        continue;
                    }
                } else if kind == "imported" {
                    continue;
                }
                if direct || follows(&site) {
                    rows.push(site);
                }
            }
        }
        Ok(rows)
    }

    pub(crate) fn outgoing(&mut self, defs: &[Value]) -> Result<Vec<Value>> {
        let mut rows = vec![];
        for d in defs {
            for kind in ["imported", "calls", "parameter_call"] {
                for mut site in self.scan(kind, "", Some((strv(d, "path"), &key(d))))? {
                    if kind == "parameter_call" {
                        site["match"] = json!("callback")
                    } else {
                        self.resolve(&mut site, kind == "imported")?;
                    }
                    rows.push(site);
                }
            }
        }
        Ok(rows)
    }

    fn expand(
        &mut self,
        defs: &[Value],
        rows: &mut Vec<Value>,
        limit: usize,
        include_unique: bool,
    ) -> Result<()> {
        let eligible =
            |site: &Value| follows(site) || (include_unique && site["match"] == "unique");
        let mut seen: BTreeSet<_> = defs.iter().map(Id::definition).collect();
        let detailed = self.depth.is_some() || self.directory.is_some();
        if detailed {
            for row in rows.iter_mut() {
                row["depth"] = json!(1);
                row["parent"] = Value::Null;
            }
        }
        let mut cursor = 0;
        let mut rank = 0;
        let mut count = rows.iter().filter(|s| eligible(s)).count();
        while cursor < rows.len() && count <= limit {
            let site = &rows[cursor];
            cursor += 1;
            if !eligible(site) {
                continue;
            }
            // Stable ranking places the strong edges first in BFS order.
            rank += 1;
            let depth = site["depth"].as_u64().unwrap_or(1);
            if self.depth.is_some_and(|max| depth >= max) {
                break;
            }
            if !seen.insert(Id::caller(site)) {
                continue;
            }
            let Some(caller) = self.caller(site)? else {
                continue;
            };
            let mut incoming = self.incoming(
                strv(&caller, "name"),
                std::slice::from_ref(&caller),
                include_unique,
            )?;
            incoming.retain(eligible);
            if detailed {
                for row in &mut incoming {
                    row["depth"] = json!(depth + 1);
                    row["parent"] = json!(rank);
                }
            }
            count += incoming.len();
            rows.extend(incoming);
        }
        Ok(())
    }

    /// The historical declaration may no longer exist on disk. Use its indexed
    /// position directly. Only test suggestions may cross a weak unique edge.
    pub(crate) fn changed_sites(
        &mut self,
        def: &Value,
        limit: usize,
    ) -> Result<(Vec<Value>, Vec<Value>, bool)> {
        let defs = std::slice::from_ref(def);
        let mut rows = self.incoming(strv(def, "name"), defs, true)?;
        self.expand(defs, &mut rows, limit, false)?;
        rows.sort_by_key(|row| match strv(row, "match") {
            _ if follows(row) => 0,
            "unique" => 1,
            _ => 2,
        });
        self.truncated |= rows.len() > limit;
        rows.truncate(limit);
        let mut suggested: Vec<_> = rows
            .iter()
            .filter(|r| r.get("target").is_some())
            .cloned()
            .collect();
        let first = suggested.len();
        self.expand(defs, &mut suggested, limit + first, true)?;
        suggested.drain(..first);
        self.truncated |= suggested.len() > limit;
        suggested.truncate(limit);
        Ok((rows, suggested, self.truncated))
    }

    pub(super) fn query(&mut self, q: &Value, file: Option<&str>, limit: usize) -> Result<Value> {
        let op = strv(q, "op");
        let name = strv(q, "name");
        if op == "impact" {
            if let Some(value) = q.get("depth") {
                self.depth = Some(
                    value
                        .as_u64()
                        .filter(|n| (1..=32).contains(n))
                        .context("impact depth must be 1..32")?,
                );
            }
            self.directory = q
                .get("scope")
                .map(|v| directory(self.graph.root, v))
                .transpose()?;
        }
        let defs = if let Some(path) = file {
            let mut defs = self.scan("definitions", name, Some((path, "")))?;
            // An exact position separates same-name declarations of one file.
            for key in ["line", "column"] {
                if let Some(n) = q.get(key).filter(|n| n.is_u64()) {
                    defs.retain(|d| d[key] == *n);
                }
            }
            Rc::new(defs)
        } else {
            self.definitions(name)?
        };
        let mut rows = if op == "callees" {
            self.outgoing(&defs)?
        } else if file.is_some() && defs.is_empty() {
            vec![]
        } else {
            self.incoming(name, &defs, true)?
        };
        if op == "impact" {
            self.expand(&defs, &mut rows, limit, false)?;
        }
        rows.sort_by_key(|row| match strv(row, "match") {
            _ if follows(row) => 0,
            "unique" => 1,
            _ => 2,
        });
        let truncated = self.truncated || rows.len() > limit;
        rows.truncate(limit);
        Ok(
            json!({"evidence":"inferred","basis":"syntax candidates; only import, local and receiver matches expand","items":rows,"truncated":truncated}),
        )
    }
}
