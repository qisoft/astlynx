//! All installed and bundled languages use the same package format.
use crate::*;
use anyhow::Result;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock},
};
use tree_sitter::{wasmtime, Parser, Query, WasmStore};
mod analyzer;
mod install;
mod models;
pub use install::manage;
pub use models::manage as manage_model;
type Files = BTreeMap<String, Vec<u8>>;
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Manifest {
    pub api: u32,
    pub id: String,
    pub version: String,
    pub extensions: Vec<String>,
    pub grammar: String,
    pub family: String,
    pub resolver: String,
    pub validator: String,
    pub config_files: Vec<String>,
    pub upstream: String,
    pub value_nodes: Vec<String>,
    pub function_values: Vec<String>,
    pub language_ids: BTreeMap<String, String>,
    pub wait_ms: u64,
    pub variants: Vec<Variant>,
}
#[derive(Deserialize)]
pub(crate) struct Variant {
    grammar: String,
    extensions: Vec<String>,
    language_id: String,
    #[serde(default)]
    validator: String,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Syntax {
    pub definitions: Vec<String>,
    pub calls: Vec<String>,
    pub references: Vec<String>,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Effects {
    pub models: BTreeMap<String, String>,
    pub conditional: Vec<Conditional>,
}
#[derive(Deserialize)]
pub(crate) struct Conditional {
    pub requires: String,
    pub calls: Vec<String>,
    pub kind: String,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Providers {
    providers: Vec<lsp::Provider>,
}
pub(crate) struct Package {
    pub meta: Manifest,
    pub syntax: Syntax,
    pub effects: Effects,
    pub providers: Vec<lsp::Provider>,
    pub key: String,
    files: Files,
    query: String,
    native: Option<parser::Module>,
}
pub(crate) struct Language {
    pub package: Arc<Package>,
    pub extensions: Vec<String>,
    pub id: String,
    pub key: String,
    pub(crate) models: Arc<models::Registry>,
    validator: String,
    grammar: String,
    asset: String,
    runtime: OnceLock<Result<Runtime, String>>,
}
pub(crate) struct Runtime {
    parser: Mutex<Parser>,
    pub query: Query,
    pub analyzer: Option<analyzer::Analyzer>,
}
pub(crate) type Modules = Vec<Language>;
pub(crate) fn find<'a>(modules: &'a [Language], ext: &str) -> Option<&'a Language> {
    modules
        .iter()
        .find(|m| m.extensions.iter().any(|e| e == ext))
}
pub(crate) fn for_path<'a>(modules: &'a [Language], path: &str) -> Option<&'a Language> {
    find(modules, Path::new(path).extension()?.to_str()?)
}
pub(crate) fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+')
}
impl Language {
    pub fn parses(&self) -> bool {
        !self.grammar.is_empty() || self.package.native.is_some()
    }
    pub fn family(&self) -> &str {
        let f = &self.package.meta.family;
        if f.is_empty() {
            &self.package.meta.id
        } else {
            f
        }
    }
    fn compile(&self) -> Result<Runtime> {
        let mut parser = Parser::new();
        let lang = if let Some(m) = &self.package.native {
            (m.grammar)()
        } else {
            let mut store = WasmStore::new(&wasmtime::Engine::default())?;
            let lang = store.load_language(
                &self.grammar,
                self.package
                    .files
                    .get(&self.asset)
                    .context("missing grammar asset")?,
            )?;
            parser.set_wasm_store(store)?;
            lang
        };
        parser.set_language(&lang)?;
        let query = Query::new(&lang, &self.package.query)?;
        for name in query.capture_names() {
            ensure!(parser::supported(name), "unsupported capture @{name}");
        }
        let analyzer = self
            .package
            .files
            .get("analyzer.wasm")
            .map(|bytes| analyzer::Analyzer::compile(bytes))
            .transpose()?;
        Ok(Runtime {
            parser: Mutex::new(parser),
            query,
            analyzer,
        })
    }
    pub fn runtime(&self) -> Result<&Runtime> {
        self.runtime
            .get_or_init(|| self.compile().map_err(|e| format!("{}: {e:#}", self.id)))
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    pub fn tree(&self, s: &str) -> Result<tree_sitter::Tree> {
        self.runtime()?
            .parser
            .lock()
            .map_err(|_| anyhow::anyhow!("parser unavailable"))?
            .parse(s, None)
            .context("parse aborted")
    }
    pub fn parse(&self, s: &str) -> Result<Vec<parser::Fact>> {
        let tree = self.tree(s)?;
        let mut facts = parser::extract(tree.root_node(), s, self, "<module>")?;
        if facts.iter().any(|f| f.kind == "diagnostics") {
            packages::validation::validate(&self.validator, s, &mut facts);
        }
        self.models.annotate(&self.validator, s, &mut facts);
        parser::bind(&mut facts);
        if let Some(hook) = self.package.native.as_ref().and_then(|n| n.extract) {
            hook(tree.root_node(), s, &mut facts)
        }
        Ok(facts)
    }
}
impl Package {
    fn read(files: Files) -> Result<Self> {
        let text = |name: &str| -> Result<&str> {
            Ok(std::str::from_utf8(
                files.get(name).map(Vec::as_slice).unwrap_or_default(),
            )?)
        };
        let meta: Manifest = toml::from_str(text("language.toml")?)?;
        ensure!(
            meta.api == 1 && valid(&meta.id) && !meta.version.is_empty(),
            "expected api = 1, id and version in language.toml"
        );
        ensure!(meta.wait_ms <= 30_000, "provider wait exceeds 30 seconds");
        ensure!(
            matches!(meta.resolver.as_str(), "" | "node"),
            "unsupported resolver"
        );
        ensure!(
            !meta.grammar.is_empty()
                || (!files.contains_key("analyzer.wasm")
                    && !files.contains_key("grammar.wasm")
                    && meta.variants.is_empty()),
            "grammar name required for parser assets"
        );
        let syntax = toml::from_str(text("syntax.toml")?)?;
        let effects = toml::from_str(text("effects.toml")?)?;
        let mut providers = toml::from_str::<Providers>(text("providers.toml")?)?.providers;
        for p in &mut providers {
            p.language = meta.id.clone();
            ensure!(
                !p.command.is_empty() && !p.command.contains('/'),
                "use a provider command on PATH"
            );
        }
        ensure!(
            !meta.grammar.is_empty() || !providers.is_empty(),
            "a grammar or provider is required"
        );
        let mut query = String::new();
        let mut h = blake3::Hasher::new();
        if meta.family == "ecmascript" {
            h.update(b"original-injection-spelling-v1");
        }
        for (k, v) in &files {
            h.update(k.as_bytes());
            h.update(&[0]);
            h.update(blake3::hash(v).as_bytes());
            if k.starts_with("queries/") && k.ends_with(".scm") {
                query.push_str(std::str::from_utf8(v)?);
                query.push('\n');
            }
        }
        Ok(Self {
            meta,
            syntax,
            providers,
            effects,
            query,
            files,
            key: h.finalize().to_hex().to_string(),
            native: None,
        })
    }
    fn native(m: &parser::Module) -> Self {
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let meta = Manifest {
            id: m.id.into(),
            extensions: strings(m.extensions),
            version: "native".into(),
            ..Default::default()
        };
        Self {
            syntax: Syntax {
                definitions: strings(m.definitions),
                calls: strings(m.calls),
                references: vec!["identifier".into()],
            },
            effects: Effects::default(),
            providers: vec![],
            key: m.id.into(),
            meta,
            native: Some(m.clone()),
            files: Files::new(),
            query: String::new(),
        }
    }
    fn expand(self, modules: &mut Modules) -> Result<()> {
        let p = Arc::new(self);
        let m = &p.meta;
        let mut add = |id: &str,
                       ext: &[String],
                       grammar: &str,
                       asset: String,
                       validator: &str|
         -> Result<()> {
            ensure!(
                valid(id) && (grammar.is_empty() || valid(grammar)) && !ext.is_empty(),
                "invalid language or grammar"
            );
            ensure!(
                ext.iter().collect::<BTreeSet<_>>().len() == ext.len()
                    && !modules.iter().any(|other| other.id == id),
                "duplicate extension or language id"
            );
            ensure!(
                matches!(validator, "" | "ts" | "tsx"),
                "unsupported validator"
            );
            for e in ext {
                ensure!(
                    valid(e) && find(modules, e).is_none(),
                    "duplicate or invalid extension: {e}"
                );
            }
            modules.push(Language {
                package: p.clone(),
                models: Arc::default(),
                id: id.into(),
                extensions: ext.to_vec(),
                // Include receiver extraction in both file stamps and blob IDs.
                key: if m.family == "ecmascript" {
                    format!("{id}:this-v1:{}", p.key)
                } else {
                    format!("{id}:{}", p.key)
                },
                validator: validator.into(),
                grammar: grammar.into(),
                asset,
                runtime: OnceLock::new(),
            });
            Ok(())
        };
        add(
            &m.id,
            &m.extensions,
            &m.grammar,
            "grammar.wasm".into(),
            &m.validator,
        )?;
        for v in &m.variants {
            ensure!(!v.grammar.is_empty(), "variant needs a grammar");
            add(
                &v.language_id,
                &v.extensions,
                &v.grammar,
                format!("{}.wasm", v.grammar),
                &v.validator,
            )?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<Option<(String, Arc<Modules>)>>);
impl Cache {
    pub fn snapshot(&self, home: &Path, native: &[parser::Module]) -> Result<Arc<Modules>> {
        let mut current = self.0.lock().unwrap();
        let _lock = install::lock(home, false)?;
        let stamp = install::stamp(home, native)?;
        if let Some((prev, m)) = &*current {
            if *prev == stamp {
                return Ok(m.clone());
            }
        }
        let mut modules = install::load(home, None)?;
        for m in native {
            Package::native(m).expand(&mut modules)?;
        }
        models::attach(home, &mut modules)?;
        let modules = Arc::new(modules);
        *current = Some((stamp, modules.clone()));
        Ok(modules)
    }
}
