//! Per-snapshot Node resolution inputs. No directory walk or node_modules lookup.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Paths {
    configs: BTreeMap<String, Options>,
    packages: BTreeMap<String, Option<(String, Value)>>,
}

#[derive(Default)]
struct Options {
    base: Option<String>,
    paths: Vec<(String, Vec<String>)>,
}

fn jsonc(bytes: &[u8]) -> Option<Value> {
    let mut text = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}')
        .to_owned();
    json_strip_comments::strip(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Parse the same bytes used for cache fingerprints, once per scan.
#[derive(Default)]
pub(crate) struct Inputs {
    manifests: BTreeMap<String, Value>,
    configs: BTreeMap<String, Value>,
    pnpm: Option<Vec<String>>,
}

impl Inputs {
    pub fn observe(&mut self, path: &str, bytes: &[u8]) {
        let name = path.rsplit('/').next().unwrap();
        if path == "pnpm-workspace.yaml" {
            #[derive(serde::Deserialize)]
            struct Workspace {
                packages: Vec<String>,
            }
            self.pnpm = serde_yaml_ng::from_slice::<Workspace>(bytes)
                .ok()
                .map(|w| w.packages);
        } else if name == "package.json" {
            if let Ok(pkg) = serde_json::from_slice(bytes) {
                self.manifests.insert(directory(path).into(), pkg);
            }
        } else if name == "jsconfig.json" || name.starts_with("tsconfig") && name.ends_with(".json")
        {
            self.configs
                .insert(path.into(), jsonc(bytes).unwrap_or_default());
        }
    }

    pub fn resolve(self, root: &Path, context: &mut BTreeMap<String, String>) -> Result<Paths> {
        self.resolve_with(|file| {
            let path = root.join(file);
            if path.canonicalize().ok().as_ref() != Some(&path) || !path.is_file() {
                return Ok(None);
            }
            let Ok(bytes) = fs::read(path) else {
                return Ok(None);
            };
            context.insert(file.to_owned(), hash(&bytes));
            Ok(Some(bytes))
        })
    }

    pub fn resolve_with(
        mut self,
        mut read: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Paths> {
        let mut paths = Paths::default();
        // Select one config per directory. A base file alone is a fallback.
        let mut selected = BTreeMap::new();
        for name in ["tsconfig.base.json", "jsconfig.json", "tsconfig.json"] {
            for file in self
                .configs
                .keys()
                .filter(|f| f.rsplit('/').next() == Some(name))
            {
                selected.insert(directory(file).to_owned(), file.clone());
            }
        }
        for (dir, file) in selected {
            let options = self.options(file, &mut read)?;
            paths.configs.insert(dir, options);
        }
        paths.add_packages(self.manifests, self.pnpm);
        Ok(paths)
    }

    fn options(
        &mut self,
        file: String,
        read: &mut impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Options> {
        let configs = &mut self.configs;
        let mut opts = Options::default();
        let mut current = file;
        let mut seen = std::collections::BTreeSet::new();
        let mut mappings = None;
        while seen.len() < 32 && seen.insert(current.clone()) {
            // Inherited files can have arbitrary names. Fingerprint them too,
            // even though they are not in the language's config_files list.
            if !configs.contains_key(&current) {
                if current
                    .split('/')
                    .any(|p| crate::index::IGNORED.contains(&p))
                {
                    break;
                }
                let Some(bytes) = read(&current)? else { break };
                configs.insert(current.clone(), jsonc(&bytes).unwrap_or_default());
            }
            let config = &configs[&current];
            let options = &config["compilerOptions"];
            if opts.base.is_none() {
                opts.base = options["baseUrl"]
                    .as_str()
                    .and_then(|s| relative(&current, s));
            }
            if mappings.is_none() {
                mappings = options["paths"]
                    .as_object()
                    .map(|m| (directory(&current).to_owned(), m.clone()));
            }
            let Some(parent) = config["extends"].as_str().filter(|s| s.starts_with('.')) else {
                break;
            };
            let Some(mut file) = relative(&current, parent) else {
                break;
            };
            if !file.ends_with(".json") {
                file.push_str(".json");
            }
            current = file;
        }
        if let Some((origin, entries)) = mappings {
            let base = Path::new(opts.base.as_ref().unwrap_or(&origin));
            for (key, values) in entries {
                let targets = values
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|s| base.join(s).to_string_lossy().into_owned())
                    .collect();
                opts.paths.push((key, targets));
            }
            opts.paths.sort_by_key(|(k, _)| {
                (
                    k.contains('*'),
                    std::cmp::Reverse(k.find('*').unwrap_or(k.len())),
                )
            });
        }
        Ok(opts)
    }
}

impl Paths {
    fn add_packages(&mut self, manifests: BTreeMap<String, Value>, pnpm: Option<Vec<String>>) {
        let patterns = pnpm.unwrap_or_else(|| {
            let workspaces = manifests
                .get("")
                .map(|p| &p["workspaces"])
                .unwrap_or(&Value::Null);
            let packages = workspaces
                .as_array()
                .or_else(|| workspaces["packages"].as_array());
            packages
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        });
        let globs: Vec<_> = patterns
            .iter()
            .filter_map(|s| {
                let pattern = s
                    .trim_start_matches('!')
                    .trim_start_matches("./")
                    .trim_end_matches('/');
                let glob = globset::GlobBuilder::new(pattern)
                    .literal_separator(true)
                    .build()
                    .ok()?;
                Some((s.starts_with('!'), glob.compile_matcher()))
            })
            .collect();
        for (dir, pkg) in manifests {
            let Some(name) = pkg["name"].as_str() else {
                continue;
            };
            if !dir.is_empty()
                && globs
                    .iter()
                    .any(|(exclude, g)| !exclude && g.is_match(&dir))
                && !globs
                    .iter()
                    .any(|(exclude, g)| *exclude && g.is_match(&dir))
            {
                self.packages
                    .entry(name.to_owned())
                    .and_modify(|p| *p = None)
                    .or_insert(Some((dir, pkg)));
            }
        }
    }

    fn options_for(&self, importer: &str) -> Option<&Options> {
        Path::new(importer)
            .ancestors()
            .skip(1)
            .find_map(|p| self.configs.get(p.to_str()?))
    }

    /// An explicit alias or workspace package can change the origin even
    /// when its target is absent from the source index.
    pub(crate) fn redirects_package(&self, importer: &str, spec: &str) -> bool {
        self.packages.contains_key(spec)
            || self.options_for(importer).is_some_and(|options| {
                options
                    .paths
                    .iter()
                    .any(|(pattern, _)| capture(pattern, spec).is_some())
            })
    }

    pub fn candidates(&self, importer: &str, spec: &str) -> Vec<String> {
        if spec.starts_with('.') {
            return relative(importer, spec).into_iter().collect();
        }
        let mut paths = vec![];
        if let Some(options) = self.options_for(importer) {
            for (pattern, targets) in &options.paths {
                if let Some(capture) = capture(pattern, spec) {
                    paths.extend(
                        targets
                            .iter()
                            .filter_map(|s| normalize(Path::new(&s.replace('*', capture)))),
                    );
                    break;
                }
            }
            if let Some(base) = &options.base {
                paths.extend(normalize(&Path::new(base).join(spec)));
            }
        }
        let split = spec
            .match_indices('/')
            .nth(usize::from(spec.starts_with('@')))
            .map_or(spec.len(), |(i, _)| i);
        let (package, subpath) = spec.split_at(split);
        if let Some(Some((dir, pkg))) = self.packages.get(package) {
            for target in entries(pkg, subpath) {
                if let Some(path) = normalize(&Path::new(dir).join(target)) {
                    if Path::new(&path).starts_with(dir) {
                        paths.push(path);
                    }
                }
            }
        }
        paths
    }
}

fn capture<'a>(pattern: &str, spec: &'a str) -> Option<&'a str> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        spec.strip_prefix(prefix)?.strip_suffix(suffix)
    } else {
        (pattern == spec).then_some("")
    }
}

fn entries(pkg: &Value, subpath: &str) -> Vec<String> {
    if let Some(exports) = pkg.get("exports") {
        let key = format!(".{subpath}");
        let mut value = exports;
        let mut part = "";
        if let Some(map) = exports
            .as_object()
            .filter(|m| m.keys().any(|k| k.starts_with('.')))
        {
            let Some((matched, target)) = map
                .iter()
                .filter_map(|(k, v)| Some((k, capture(k, &key)?, v)))
                .max_by_key(|(k, _, _)| (!k.contains('*'), k.len()))
                .map(|(_, part, v)| (part, v))
            else {
                return vec![];
            };
            value = target;
            part = matched;
        } else if !subpath.is_empty() {
            return vec![];
        }
        for _ in 0..8 {
            if let Some(s) = value.as_str().filter(|s| s.starts_with("./")) {
                return vec![s.replace('*', part)];
            }
            let Some(next) = ["source", "import", "default"]
                .iter()
                .find_map(|k| value.get(k))
            else {
                break;
            };
            value = next;
        }
        return vec![];
    }
    if let Some(path) = subpath.strip_prefix('/') {
        return vec![path.into(), format!("src/{path}")];
    }
    let mut targets: Vec<_> = ["source", "module", "main"]
        .iter()
        .filter_map(|k| pkg[k].as_str().map(String::from))
        .collect();
    targets.extend(["src/index".into(), "index".into()]);
    targets
}
