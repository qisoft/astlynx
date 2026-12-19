//! Follow indexed exports only. Resolve reverse candidates forward before
//! accepting them so an unrelated package cannot contribute a caller.
use super::*;
use crate::graph::Graph;
use rusqlite::params;
use std::collections::BTreeSet;

const MAX_EXPORTS: usize = 64;

impl Graph<'_> {
    pub(crate) fn indexed_module(&self, importer: &str, spec: &str) -> Result<Option<String>> {
        let mut stmt = self
            .c
            .prepare_cached("SELECT 1 FROM files WHERE root=? AND path=?")?;
        for candidate in self.paths.candidates(importer, spec) {
            let mut found = None;
            for path in files(&candidate) {
                if stmt.exists(params![self.root, path])? {
                    if found.is_some() {
                        return Ok(None);
                    }
                    found = Some(path);
                }
            }
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    pub(crate) fn node_import(
        &self,
        site: &Value,
        spec: &str,
        deps: &mut BTreeSet<String>,
    ) -> Result<Option<(String, String)>> {
        let Some(file) = self.indexed_module(strv(site, "path"), spec)? else {
            return Ok(None);
        };
        let mut pending = vec![(file, strv(site, "name").to_owned())];
        let mut seen = BTreeSet::new();
        let mut targets = BTreeSet::new();
        let mut budget = MAX_EXPORTS;
        while let Some((file, name)) = pending.pop() {
            if !seen.insert((file.clone(), name.clone())) {
                continue;
            }
            // A new competing declaration can change an intermediate
            // star lookup without changing either endpoint of the trace.
            deps.insert(name.clone());
            let scope = Some((file.as_str(), "<module>"));
            let named = self.rows("reexport", &name, scope, 2)?;
            if named.len() > 1 {
                return Ok(None);
            }
            let local = if let Some(export) = named.first() {
                let Some((original, source)) = strv(export, "detail").split_once(':') else {
                    return Ok(None);
                };
                if !source.is_empty() {
                    if budget == 0 {
                        return Ok(None);
                    }
                    budget -= 1;
                    let Some(next) = self.indexed_module(&file, source)? else {
                        return Ok(None);
                    };
                    pending.push((next, original.to_owned()));
                    continue;
                }
                original.to_owned()
            } else if !self
                .rows("published", &name, Some((&file, "")), 1)?
                .is_empty()
            {
                name
            } else {
                let stars = self.rows("reexport", "*", scope, budget + 1)?;
                if stars.len() > budget {
                    return Ok(None);
                }
                budget -= stars.len();
                for star in stars {
                    let Some(next) = self.indexed_module(&file, strv(&star, "detail"))? else {
                        return Ok(None);
                    };
                    pending.push((next, name.clone()));
                }
                continue;
            };
            if self.rows("definitions", &local, scope, 2)?.len() != 1 {
                return Ok(None);
            }
            targets.insert((file, local));
            if targets.len() > 1 {
                return Ok(None);
            }
        }
        Ok(targets.pop_first())
    }

    pub(crate) fn imported_names(&self, name: &str) -> Result<(BTreeSet<String>, bool)> {
        let mut pending = vec![name.to_owned()];
        let mut names = BTreeSet::new();
        while let Some(next) = pending.pop() {
            if !names.insert(next.clone()) {
                continue;
            }
            if names.len() > MAX_EXPORTS {
                names.remove(&next);
                return Ok((names, true));
            }
            let aliases = self.rows("export_alias", &next, None, MAX_EXPORTS + 1)?;
            if aliases.len() > MAX_EXPORTS {
                return Ok((names, true));
            }
            for alias in aliases {
                pending.push(strv(&alias, "detail").to_owned());
            }
        }
        Ok((names, false))
    }
}
