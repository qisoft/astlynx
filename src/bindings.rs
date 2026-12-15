//! Conservative mapping from an import specifier to indexed module paths.
//! Resolution never reads package code outside the current root.
use crate::*;

#[derive(Default)]
pub(crate) struct Paths(Vec<(String, Vec<String>)>);

impl Paths {
    pub fn load(root: &str) -> Self {
        let mut paths = Self::default();
        for file in ["tsconfig.json", "tsconfig.base.json", "jsconfig.json"] {
            let Ok(config) = read_json(&Path::new(root).join(file), Value::Null) else {
                continue;
            };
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

pub fn matches(candidate: &str, path: &str) -> bool {
    path == candidate
        || path.strip_prefix(candidate).is_some_and(|tail| {
            matches!(
                tail.strip_prefix("/index").unwrap_or(tail),
                ".ts" | ".tsx" | ".js" | ".jsx" | ".mjs" | ".mts" | ".cjs" | ".cts"
            )
        })
}
