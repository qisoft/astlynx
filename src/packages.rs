//! Demand-driven traversal of installed JS/TS modules. All path-sensitive
//! state, including resolver caches, lives for one query.
use crate::*;
use oxc_resolver::{ResolveOptions, Resolver};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
mod maps;
mod unit;
pub(crate) mod validation;
use unit::Unit;
const MAX_FILES: usize = 48;
const MAX_NODES: usize = 64;
const MAX_EDGES: usize = 192;

struct File {
    path: PathBuf,
    dir: PathBuf,
    package: String,
    version: String,
    code: String,
    unit: Unit,
}
#[derive(Clone)]
struct Target {
    file: Rc<File>,
    name: String,
}

pub struct Libraries<'a> {
    root: &'a Path,
    modules: &'a [languages::Language],
    db: &'a Connection,
    config: &'a Value,
    resolver: Resolver,
    files: BTreeMap<PathBuf, Rc<File>>,
    visited: BTreeSet<(PathBuf, String)>,
    pub nodes: Vec<Value>,
    pub edges: Vec<Value>,
    pub truncated: bool,
    pub attempted: bool,
    storage_error: Option<anyhow::Error>,
    parsed: usize,
    bytes: usize,
    resolutions: usize,
}
impl<'a> Libraries<'a> {
    pub fn new(
        modules: &'a [languages::Language],
        db: &'a Connection,
        root: &'a str,
        config: &'a Value,
        require: bool,
    ) -> Self {
        let resolver = Resolver::new(ResolveOptions {
            condition_names: vec![
                if require { "require" } else { "import" }.into(),
                "node".into(),
            ],
            main_fields: if require {
                vec!["main".into()]
            } else {
                vec!["module".into(), "main".into()]
            },
            extensions: [".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx", ".mts", ".cts"]
                .map(String::from)
                .to_vec(),
            ..Default::default()
        });
        Self {
            root: Path::new(root),
            modules,
            db,
            config,
            resolver,
            files: BTreeMap::new(),
            visited: BTreeSet::new(),
            nodes: vec![],
            edges: vec![],
            truncated: false,
            attempted: false,
            storage_error: None,
            parsed: 0,
            bytes: 0,
            resolutions: 0,
        }
    }
    fn load(&mut self, base: &Path, spec: &str) -> Result<Rc<File>> {
        // Resolution failures are evidence boundaries. A storage failure must
        // escape even a speculative star export so Ledger can retry the WAL snapshot.
        ensure!(self.storage_error.is_none(), "storage unavailable");
        match self.load_file(base, spec) {
            Err(e) if e.is::<rusqlite::Error>() => {
                self.storage_error = Some(e);
                bail!("storage unavailable")
            }
            result => result,
        }
    }

    fn load_file(&mut self, base: &Path, spec: &str) -> Result<Rc<File>> {
        self.resolutions += 1;
        if self.resolutions > 256 {
            self.truncated = true;
            bail!("resolution limit")
        }
        ensure!(
            !spec.is_empty() && !spec.starts_with('/') && !spec.contains([':', '\\', '?', '#']),
            "unsupported module specifier"
        );
        if !spec.starts_with('.') {
            ensure!(
                !spec
                    .split('/')
                    .any(|p| p == ".." || p == "." || p.is_empty()),
                "invalid package path"
            )
        }
        let resolved = self
            .resolver
            .resolve(base, spec)
            .context("module not installed or not exported")?;
        let path = resolved.path().canonicalize()?;
        let rel = path
            .strip_prefix(self.root)
            .context("dependency outside project")?;
        ensure!(
            rel.iter().any(|p| p == "node_modules"),
            "not an installed library"
        );
        if let Some(file) = self.files.get(&path) {
            return Ok(file.clone());
        }
        let size = path.metadata()?.len() as usize;
        if self.files.len() >= MAX_FILES
            || size > 2 * 1024 * 1024
            || self.bytes + size > 8 * 1024 * 1024
        {
            self.truncated = true;
            bail!("library file or byte limit")
        }
        ensure!(path.is_file(), "not a source file");
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        ensure!(
            ![".d.ts", ".d.mts", ".d.cts"]
                .iter()
                .any(|suffix| path.to_string_lossy().ends_with(suffix)),
            "declaration only"
        );
        let m = languages::find(self.modules, ext)
            .filter(|m| m.package.meta.resolver == "node" && m.parses())
            .context("unsupported package file")?;
        let mut pkg = None;
        for dir in path.ancestors().skip(1).take_while(|d| {
            d.starts_with(self.root) && d.file_name().is_none_or(|v| v != "node_modules")
        }) {
            let manifest = dir.join("package.json");
            if !manifest.is_file() {
                continue;
            }
            ensure!(
                manifest.canonicalize()?.starts_with(dir)
                    && manifest.metadata()?.len() < 2 * 1024 * 1024,
                "unsafe package manifest"
            );
            let v: Value = serde_json::from_slice(&fs::read(manifest)?)?;
            if let Some(name) = v["name"].as_str() {
                pkg = Some((
                    dir.to_owned(),
                    name.to_owned(),
                    v["version"].as_str().unwrap_or("unknown").to_owned(),
                ));
                break;
            }
        }
        let (dir, package, version) = pkg.context("missing package metadata")?;
        let code = fs::read_to_string(&path)?;
        self.bytes += code.len();
        let key = hash(&serde_json::to_vec(&(
            3,
            &m.key,
            &package,
            &version,
            hash(code.as_bytes()),
        ))?);
        let cached = self
            .db
            .query_row("SELECT data FROM library_units WHERE id=?", [&key], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .optional()?;
        let unit = if let Some(bytes) = cached {
            serde_json::from_slice(&bytes)?
        } else {
            let unit = Unit::parse(m, &code)?;
            self.db.execute(
                "INSERT INTO library_units VALUES(?,?)",
                params![key, serde_json::to_vec(&unit)?],
            )?;
            self.parsed += 1;
            unit
        };
        let root = self.root.to_str().unwrap();
        if !self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM library_refs WHERE root=? AND id=?)",
            params![root, key],
            |r| r.get::<_, bool>(0),
        )? {
            self.db
                .execute("INSERT INTO library_refs VALUES(?,?)", params![root, key])?;
        }
        let file = Rc::new(File {
            path: path.clone(),
            dir,
            package,
            version,
            code,
            unit,
        });
        self.files.insert(path, file.clone());
        Ok(file)
    }
    fn resolve(
        &mut self,
        file: Rc<File>,
        name: &str,
        public: bool,
        depth: usize,
    ) -> Result<Target> {
        if depth > 16 {
            self.truncated = true;
            bail!("re-export depth limit")
        }
        let u = &file.unit;
        if public {
            if let Some((source, original)) = u.exports.get(name) {
                if source.is_empty() {
                    return self.resolve(file.clone(), original, false, depth + 1);
                }
                let imported = self.load(file.path.parent().unwrap(), source)?;
                return self.resolve(imported, original, true, depth + 1);
            }
            let mut found = None;
            if name != "default" {
                for spec in &u.stars {
                    let Ok(next) = self.load(file.path.parent().unwrap(), spec) else {
                        continue;
                    };
                    if let Ok(target) = self.resolve(next, name, true, depth + 1) {
                        ensure!(found.is_none(), "ambiguous star export");
                        found = Some(target);
                    }
                }
            }
            return found.context("no supported runtime export");
        }
        if let Some((source, original)) = u.imports.get(name) {
            let next = self.load(file.path.parent().unwrap(), source)?;
            return self.resolve(next, original, true, depth + 1);
        }
        ensure!(u.definitions.contains_key(name), "no local definition");
        Ok(Target {
            file,
            name: name.into(),
        })
    }
    fn location(&self, file: &File, line: usize, col: usize) -> Value {
        json!({"path":file.path.strip_prefix(self.root).unwrap(),"package":file.package,"version":file.version,"line":line,"column":col})
    }
    pub fn follow(
        &mut self,
        importer: &str,
        module: &str,
        name: &str,
        chain: Vec<Value>,
        events: &mut Vec<Value>,
    ) {
        self.attempted = true;
        let target = (|| {
            ensure!(!module.starts_with('.'), "relative project import");
            let base = if importer.is_empty() {
                self.root.to_owned()
            } else {
                let file = self.root.join(importer).canonicalize()?;
                ensure!(
                    file.starts_with(self.root) && file.is_file(),
                    "invalid importer"
                );
                file.parent().unwrap().to_owned()
            };
            let entry = self.load(&base, module)?;
            self.resolve(entry, name, true, 0)
        })();
        match target{
        Ok(target)=>self.walk(target,chain,events),
        Err(e)=>events.push(json!({"kind":"external","module":module,"target":name,"chain":chain,"evidence":"unknown","reason":e.to_string()}))
    }
    }
    fn walk(&mut self, target: Target, chain: Vec<Value>, events: &mut Vec<Value>) {
        if self.nodes.len() >= MAX_NODES || chain.len() > 32 || events.len() >= 256 {
            self.truncated = true;
            return;
        }
        let Target { file, name } = target;
        let def = &file.unit.definitions[&name];
        let mut node = self.location(&file, def.line, def.column);
        node["name"] = json!(name);
        if !self.visited.insert((file.path.clone(), name.clone())) {
            if chain
                .iter()
                .any(|s| s["path"] == node["path"] && s["from"] == name)
            {
                events.push(json!({"kind":"cycle","chain":chain,"evidence":"inferred","reason":"recursive library call"}));
            }
            return;
        }
        if let Some(original) = maps::original(self.root, &file.path, &file.dir, &file.code, def) {
            node["original"] = original
        }
        if let Some(line) = file.code.lines().nth(def.line - 1) {
            node["snippet"] = json!(line.trim().chars().take(200).collect::<String>());
        }
        if file.unit.partial {
            node["partial_extraction"] = json!(true);
        }
        self.nodes.push(node);
        for site in &def.sites {
            if self.edges.len() >= MAX_EDGES || events.len() >= 256 {
                self.truncated = true;
                break;
            }
            let mut step = self.location(&file, site.line, site.column);
            step["from"] = json!(name);
            step["via"] = json!(site.expr);
            let mut path = chain.clone();
            path.push(step.clone());
            let expr = &site.expr;
            if site.kind == "dispatch" {
                events.push(json!({"kind":"dispatch","chain":path,"evidence":"unknown","reason":"unresolved library callback or factory"}));
                continue;
            }
            if !site.kind.is_empty() {
                events.push(json!({"kind":site.kind,"chain":path,"evidence":"inferred","reason":"library syntax"}));
                continue;
            }
            self.edges.push(step);
            if let Some(custom) = self.config["models"][expr].as_array() {
                for kind in custom.iter().filter(|e| e.is_string()).take(32) {
                    events.push(json!({"kind":kind,"chain":path,"evidence":"declared","reason":"configured library model"}));
                }
            } else if file.unit.imports.contains_key(expr)
                || file.unit.definitions.contains_key(expr)
            {
                match self.resolve(file.clone(),expr,false,0){
                Ok(next)=>self.walk(next,path,events),
                Err(e)=>events.push(json!({"kind":"external","chain":path,"evidence":"unknown","reason":e.to_string()}))
            }
            } else if let Some(kind) =
                languages::for_path(self.modules, &file.path.to_string_lossy())
                    .and_then(|m| m.package.effects.models.get(expr).map(String::as_str))
                    .or_else(|| graph::model(expr))
            {
                events.push(json!({"kind":kind,"chain":path,"evidence":"inferred","reason":"built-in call spelling"}))
            } else {
                events.push(json!({"kind":"dispatch","chain":path,"evidence":"unknown","reason":"unresolved library call"}))
            }
        }
    }
    pub fn attach(self, result: &mut Value) -> Result<()> {
        if let Some(error) = self.storage_error {
            return Err(error);
        }
        if self.parsed > 0 {
            self.db.execute_batch("DELETE FROM library_units WHERE rowid IN (SELECT rowid FROM library_units ORDER BY rowid DESC LIMIT -1 OFFSET 2048);
          DELETE FROM library_refs WHERE id NOT IN (SELECT id FROM library_units);")?;
        }
        result["library_cache"] = json!({"parsed":self.parsed,"reused":self.files.len()-self.parsed,"bytes_read":self.bytes});
        result["libraries"] = json!(self.nodes);
        result["library_calls"] = json!(self.edges);
        Ok(())
    }
}

pub(crate) fn configure_server(root: &Path, cmd: &Path, options: &mut Value) -> Result<()> {
    options["tsserver"] = json!({"useSyntaxServer":"never"});
    let local = root.join("node_modules/typescript/lib/tsserver.js");
    let bundled = cmd.parent().unwrap().join("../typescript/lib/tsserver.js");
    if !local.exists() && bundled.is_file() {
        options["tsserver"]["path"] = json!(bundled.canonicalize()?);
    }
    Ok(())
}
