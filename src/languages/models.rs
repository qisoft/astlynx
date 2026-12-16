//! Data-only model packs share the language installer's transport and lock.
use super::*;
use std::io::Write;
mod matcher;

const LIMIT: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    api: u32,
    id: String,
    version: String,
    module: String,
    export: String,
    rules: Vec<Rule>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Receiver {
    Static,
    Instance,
    Delegate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    receiver: Receiver,
    methods: Vec<String>,
    effects: Vec<String>,
    increment_in: Option<String>,
}

struct Pack {
    manifest: Manifest,
    digest: String,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_$".contains(&c))
}

impl Pack {
    fn read(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= LIMIT, "oversized model manifest");
        let m: Manifest = toml::from_str(std::str::from_utf8(bytes)?)?;
        ensure!(
            m.api == 1 && valid(&m.id) && m.version.len() <= 96 && m.version.split('.').all(valid),
            "expected model api = 1, id and version"
        );
        let parts: Vec<_> = m.module.split('/').collect();
        let package_part = |s: &str| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        };
        ensure!(
            match parts.as_slice() {
                [name] => package_part(name),
                [scope, name] =>
                    scope.strip_prefix('@').is_some_and(package_part) && package_part(name),
                _ => false,
            } && identifier(&m.export)
                && !m.rules.is_empty(),
            "expected package name, export and rules"
        );
        for r in &m.rules {
            ensure!(
                !r.methods.is_empty()
                    && r.methods.iter().all(|s| identifier(s))
                    && r.increment_in.as_deref().is_none_or(identifier),
                "invalid model method or increment field"
            );
            ensure!(
                (1..=8).contains(&r.effects.len())
                    && r.effects
                        .iter()
                        .all(|s| s.len() <= 96 && s.split('.').all(valid)),
                "invalid model effects"
            );
        }
        Ok(Self {
            manifest: m,
            digest: hash(bytes),
        })
    }

    fn info(&self) -> Value {
        let m = &self.manifest;
        json!({"id":m.id,"version":m.version,"module":m.module,"export":m.export,"digest":self.digest})
    }
}

#[derive(Default)]
pub(crate) struct Registry(Vec<Pack>);

impl Registry {
    fn load(home: &Path, replacement: Option<Pack>) -> Result<Self> {
        let mut paths = install::installed(home, ".model")?;
        let mut packs = Vec::new();
        if let Some(pack) = replacement {
            paths.remove(&pack.manifest.id);
            packs.push(pack);
        }
        for (id, path) in paths {
            ensure!(
                path.metadata()?.len() <= LIMIT as u64,
                "oversized model pack"
            );
            let pack = Pack::read(&fs::read(path)?)?;
            ensure!(pack.manifest.id == id, "model identity mismatch");
            packs.push(pack);
        }
        let mut keys = BTreeSet::new();
        for pack in &packs {
            let m = &pack.manifest;
            for r in &m.rules {
                for method in &r.methods {
                    ensure!(
                        keys.insert((&m.module, &m.export, r.receiver, method)),
                        "ambiguous model for {} {}.{method}",
                        m.module,
                        m.export
                    );
                }
            }
        }
        Ok(Self(packs))
    }

    pub(crate) fn active(&self) -> bool {
        !self.0.is_empty()
    }
}

pub(super) fn attach(home: &Path, modules: &mut Modules) -> Result<()> {
    let registry = Arc::new(Registry::load(home, None)?);
    if registry.active() {
        let digest = hash(&serde_json::to_vec(
            &registry.0.iter().map(|p| &p.digest).collect::<Vec<_>>(),
        )?);
        for module in modules
            .iter_mut()
            .filter(|m| m.family() == "ecmascript" && m.package.meta.resolver == "node")
        {
            module.key.push_str(&format!(":models-v1:{digest}"));
            module.models = registry.clone();
        }
    }
    Ok(())
}

pub fn manage(home: &Path, action: &str, spec: &str) -> Result<Value> {
    match action {
        "list" => {
            let _lock = install::lock(home, false)?;
            Ok(
                json!({"models":Registry::load(home,None)?.0.iter().map(Pack::info).collect::<Vec<_>>()}),
            )
        }
        "remove" => {
            ensure!(valid(spec), "invalid model id");
            let _lock = install::lock(home, true)?;
            fs::remove_file(home.join("languages").join(format!("{spec}.model")))?;
            Ok(json!({"removed":spec}))
        }
        "install" | "check" => manage_files(home, action, &install::fetch(spec)?),
        _ => bail!("use install, check, list or remove"),
    }
}

pub(super) fn manage_files(home: &Path, action: &str, files: &Files) -> Result<Value> {
    ensure!(
        files
            .keys()
            .all(|key| matches!(key.as_str(), "model.toml" | "LICENSE")),
        "model packages cannot contain language resources"
    );
    let bytes = files.get("model.toml").context("missing model.toml")?;
    let pack = Pack::read(bytes)?;
    let mut result = pack.info();
    result["action"] = json!(action);
    let path = home
        .join("languages")
        .join(format!("{}.model", pack.manifest.id));
    let _lock = install::lock(home, action == "install")?;
    Registry::load(home, Some(pack))?;
    if action == "install" {
        let mut tmp = tempfile::NamedTempFile::new_in(home.join("languages"))?;
        tmp.write_all(bytes)?;
        tmp.flush()?;
        tmp.persist(path)?;
    }
    Ok(result)
}

impl Registry {
    pub(crate) fn apply(
        &self,
        rows: &[Value],
        site: &Value,
        graph: &crate::graph::Graph,
        chain: &[Value],
        events: &mut Vec<Value>,
    ) -> Result<bool> {
        for row in rows
            .iter()
            .filter(|r| r["line"] == site["line"] && r["column"] == site["column"])
        {
            let data: Value = serde_json::from_str(strv(row, "detail"))?;
            if data["expr"] != site["detail"] {
                continue;
            }
            let pack = self
                .0
                .iter()
                .find(|p| p.manifest.id == row["name"])
                .context("unknown effect model")?;
            let importer = strv(site, "path");
            let spec = &pack.manifest.module;
            if graph.paths.redirects_package(importer, spec) {
                return Ok(false);
            }
            // baseUrl also suggests a path for external dependencies. Only
            // suppress the model if that fallback matches an indexed file.
            for candidate in graph.paths.candidates(importer, spec) {
                let mut stmt = graph
                    .c
                    .prepare_cached("SELECT 1 FROM files WHERE root=? AND path=?")?;
                for file in bindings::files(&candidate) {
                    if stmt.exists(rusqlite::params![graph.root, file])? {
                        return Ok(false);
                    }
                }
            }
            for kind in data["effects"]
                .as_array()
                .context("missing model effects")?
            {
                events.push(json!({"kind":kind,"chain":chain,"evidence":"inferred","reason":"installed library model","model":pack.info()}));
            }
            return Ok(true);
        }
        Ok(false)
    }
}
