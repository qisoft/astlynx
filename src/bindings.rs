//! Conservative mapping from an import specifier to indexed module paths.
//! Resolution never reads package code outside the current root.
use crate::*;

mod config;
pub(crate) use config::{Inputs, Paths};

fn normalize(p: &Path) -> Option<String> {
    use std::path::Component;
    let mut path = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(v) => path.push(v),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    path.to_str().map(String::from)
}

pub fn relative(importer: &str, spec: &str) -> Option<String> {
    normalize(&Path::new(importer).parent()?.join(spec))
}

/// Candidate source files for a runtime specifier. Do not select by
/// spelling across the entire repository when the import provides a path.
pub fn files(candidate: &str) -> Vec<String> {
    let mut paths = vec![candidate.to_owned()];
    match candidate.rsplit_once('.') {
        Some((base, "js")) => paths.extend([format!("{base}.ts"), format!("{base}.tsx")]),
        Some((base, "jsx")) => paths.push(format!("{base}.tsx")),
        Some((base, "mjs")) => paths.push(format!("{base}.mts")),
        Some((base, "cjs")) => paths.push(format!("{base}.cts")),
        _ => {
            for stem in [candidate.to_owned(), format!("{candidate}/index")] {
                for ext in ["ts", "tsx", "js", "jsx", "mjs", "mts", "cjs", "cts"] {
                    paths.push(format!("{stem}.{ext}"));
                }
            }
        }
    }
    paths
}

mod resolve;

/// Keep path-independent, bidirectional name facts. Fold an import followed
/// by a separate export clause into the equivalent direct re-export.
pub(crate) fn bind_exports(
    facts: &mut Vec<parser::Fact>,
    aliases: &std::collections::BTreeMap<String, String>,
) {
    use std::collections::HashMap;
    if !facts.iter().any(|f| f.kind == "export") {
        return;
    }
    let imports: HashMap<_, _> = facts
        .iter()
        .filter(|f| f.kind == "package")
        .map(|f| (f.name.clone(), f.detail.clone()))
        .collect();
    let sources: HashMap<_, _> = facts
        .iter()
        .filter(|f| f.kind == "export_source")
        .map(|f| ((f.line, f.col), f.detail.clone()))
        .collect();
    let mut reverse = vec![];
    facts.retain_mut(|f| {
        if f.kind == "export_source" {
            return false;
        }
        if f.kind == "export" {
            let mut source = &sources[&(f.line, f.col)];
            if source.is_empty() {
                if let Some(module) = imports.get(&f.detail) {
                    source = module;
                    if let Some(original) = aliases.get(&f.detail) {
                        f.detail.clone_from(original);
                    }
                }
            }
            if f.detail != f.name {
                reverse.push(parser::Fact {
                    kind: "export_alias",
                    name: f.detail.clone(),
                    detail: f.name.clone(),
                    owner: f.owner.clone(),
                    line: f.line,
                    col: f.col,
                });
            }
            f.kind = "reexport";
            // Identifiers cannot contain a colon. Specifiers may contain one.
            f.detail.push(':');
            f.detail.push_str(source);
        }
        true
    });
    facts.extend(reverse);
}

/// Only infer callback and injection edges for identifiers with a visible
/// declaration or import. Leave unknown receiver dispatch alone.
pub(crate) fn bind_callbacks(facts: &mut Vec<parser::Fact>) {
    use std::collections::{HashMap, HashSet};
    if !facts
        .iter()
        .any(|f| matches!(f.kind, "injection" | "callback"))
    {
        return;
    }
    let mut known = HashSet::new();
    let mut injections = HashMap::new();
    for f in facts.iter() {
        let key = || (f.owner.clone(), f.name.clone());
        match f.kind {
            "package" | "definitions" => {
                known.insert(key());
            }
            "injection" => {
                injections
                    .entry(key())
                    .and_modify(|v| *v = None)
                    .or_insert(Some(f.detail.clone()));
            }
            _ => {}
        }
    }
    let mut spellings = Vec::new();
    facts.retain_mut(|f| {
        let visible = |name: &str| {
            known.contains(&(f.owner.clone(), name.into()))
                || known.contains(&("<module>".into(), name.into()))
        };
        match f.kind {
            "injection" => return false,
            "callback" => {
                if !visible(&f.name) {
                    return false;
                }
                f.kind = "calls";
            }
            "calls" => {
                if let Some(Some(target)) = injections.get(&(f.owner.clone(), f.detail.clone())) {
                    if visible(target) {
                        // Resolution needs the injected binding. Discovery also
                        // needs the original spelling and receiver coordinates.
                        spellings.push(parser::Fact {
                            kind: "injected_call",
                            name: f.name.clone(),
                            detail: f.detail.clone(),
                            owner: f.owner.clone(),
                            line: f.line,
                            col: f.col,
                        });
                        f.detail.clone_from(target);
                        f.name.clone_from(target);
                    }
                }
            }
            _ => {}
        }
        true
    });
    facts.extend(spellings);
}
