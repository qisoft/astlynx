//! Conservative mapping from an import specifier to indexed module paths.
//! Resolution never reads package code outside the current root.
use crate::*;

#[derive(Default)]
pub(crate) struct Paths(Vec<(String, Vec<String>)>);

impl Paths {
    pub fn load(root: &str) -> Self {
        Self::from_configs(|file| {
            read_json(&Path::new(root).join(file), Value::Null).unwrap_or_default()
        })
    }

    pub fn from_configs(mut read: impl FnMut(&str) -> Value) -> Self {
        let mut paths = Self::default();
        for file in ["tsconfig.json", "tsconfig.base.json", "jsconfig.json"] {
            let config = read(file);
            let opts = &config["compilerOptions"];
            let Some(entries) = opts["paths"].as_object() else {
                continue;
            };
            let base = Path::new(opts["baseUrl"].as_str().unwrap_or(""));
            for (pattern, values) in entries {
                let targets = values
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|s| base.join(s).to_string_lossy().into_owned())
                    .collect();
                paths.0.push((pattern.clone(), targets));
            }
        }
        paths
            .0
            .sort_by_key(|(p, _)| (p.contains('*'), std::cmp::Reverse(p.len())));
        paths
    }

    pub fn candidates(&self, importer: &str, spec: &str) -> Vec<String> {
        if spec.starts_with('.') {
            return relative(importer, spec).into_iter().collect();
        }
        for (pattern, targets) in &self.0 {
            let capture = if let Some((prefix, suffix)) = pattern.split_once('*') {
                let Some(sub) = spec
                    .strip_prefix(prefix)
                    .and_then(|s| s.strip_suffix(suffix))
                else {
                    continue;
                };
                sub
            } else if spec == pattern {
                ""
            } else {
                continue;
            };
            return targets
                .iter()
                .filter_map(|s| normalize(Path::new(&s.replace('*', capture))))
                .collect();
        }
        vec![]
    }
}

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
