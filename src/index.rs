use crate::*;
use rusqlite::{params, Connection};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::MetadataExt;

pub fn open(home: &Path) -> Result<Connection> {
    let c = Connection::open(home.join("ledger-v1.sqlite"))?;
    c.busy_timeout(std::time::Duration::from_secs(90))?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA cache_size=-8192; PRAGMA temp_store=FILE;
 CREATE TABLE IF NOT EXISTS library_units(id TEXT PRIMARY KEY,data BLOB);
 CREATE TABLE IF NOT EXISTS library_refs(root TEXT,id TEXT,PRIMARY KEY(root,id));
 CREATE TABLE IF NOT EXISTS blobs(id TEXT PRIMARY KEY,summary TEXT,oid TEXT);
 CREATE TABLE IF NOT EXISTS facts(blob TEXT,kind TEXT,name TEXT,owner TEXT,line INT,col INT,detail TEXT);
 CREATE INDEX IF NOT EXISTS by_name ON facts(kind,name,blob);
 CREATE INDEX IF NOT EXISTS by_owner ON facts(blob,owner,kind);
 CREATE TABLE IF NOT EXISTS files(root TEXT,path TEXT,stamp TEXT,blob TEXT,PRIMARY KEY(root,path));
 CREATE INDEX IF NOT EXISTS by_blob ON files(root,blob);
 CREATE TABLE IF NOT EXISTS baseline(base TEXT,path TEXT,oid TEXT,PRIMARY KEY(base,path));
 CREATE TABLE IF NOT EXISTS roots(root TEXT PRIMARY KEY,base TEXT,config TEXT);
 CREATE TABLE IF NOT EXISTS memo(root TEXT,name TEXT,result TEXT,PRIMARY KEY(root,name));
 CREATE TABLE IF NOT EXISTS deps(root TEXT,name TEXT,target TEXT,PRIMARY KEY(root,target,name));")?;
    Ok(c)
}
fn git(root: &Path, args: &[&str]) -> String {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().into())
        .unwrap_or_default()
}
pub fn clean(c: &Connection, r: &str) -> Result<()> {
    for table in ["files", "roots", "memo", "deps", "library_refs"] {
        c.execute(&format!("DELETE FROM {table} WHERE root=?"), [r])?;
    }
    c.execute_batch(
        "DELETE FROM library_units WHERE id NOT IN (SELECT id FROM library_refs);
 DELETE FROM baseline WHERE base NOT IN (SELECT base FROM roots);
 DELETE FROM blobs WHERE id NOT IN (SELECT blob FROM files);
 DELETE FROM facts WHERE blob NOT IN (SELECT id FROM blobs);",
    )?;
    Ok(())
}
fn invalidate(c: &Connection, r: &str, blob: &str) -> Result<()> {
    // A changed star export may affect any imported name.
    c.execute("DELETE FROM memo WHERE root=?1 AND EXISTS(SELECT 1 FROM facts WHERE blob=?2 AND kind='reexport')",params![r,blob])?;
    c.execute("DELETE FROM memo WHERE root=?1 AND name IN (SELECT name FROM deps WHERE root=?1 AND target IN (SELECT name FROM facts INDEXED BY by_owner WHERE blob=?2 AND kind='definitions'))",params![r,blob])?;
    Ok(())
}
fn config_file(name: &str) -> bool {
    matches!(
        name,
        "Cargo.lock"
            | "Cargo.toml"
            | "rust-toolchain.toml"
            | "rust-toolchain"
            | "package.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "pyproject.toml"
            | "uv.lock"
            | "requirements.txt"
            | "global.json"
            | "go.mod"
            | "go.sum"
            | "packages.lock.json"
            | "Directory.Build.props"
            | ".astlynx.json"
            | ".semledger.json"
            | ".python-version"
            | ".nvmrc"
            | "jsconfig.json"
            | "pyrightconfig.json"
    ) || name.ends_with(".csproj")
        || name.starts_with("tsconfig")
        || name.ends_with(".sln")
}
const IGNORED: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    "obj",
    "dist",
    ".next",
    ".cache",
];
// Git object IDs are for comparing with HEAD only. Facts always use BLAKE3.
fn baseline(
    c: &Connection,
    root: &Path,
    base: &str,
    head: &str,
    modules: &[parser::Module],
) -> Result<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM baseline WHERE base=?)",
        [base],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    if head.is_empty() {
        c.execute("INSERT INTO baseline SELECT ?1,f.path,b.oid FROM files f JOIN blobs b ON b.id=f.blob WHERE f.root=?1",[base])?;
        return Ok(());
    }
    let tree = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-tree", "-rz", head, "--", "."])
        .output()?;
    ensure!(tree.status.success(), "cannot read Git tree");
    let mut insert = c.prepare("INSERT INTO baseline VALUES(?,?,?)")?;
    for entry in tree.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some((meta, path)) = std::str::from_utf8(entry)?.split_once('\t') else {
            continue;
        };
        if !meta.starts_with("100") || path.split('/').any(|p| IGNORED.contains(&p)) {
            continue;
        }
        let ext = Path::new(path)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("");
        if modules.iter().any(|m| m.extensions.contains(&ext)) {
            let oid = meta.split_whitespace().last().context("missing oid")?;
            insert.execute(params![base, path, oid])?;
        }
    }
    Ok(())
}
pub fn refresh(c: &Connection, root: &Path, modules: &[parser::Module], op: &str) -> Result<Value> {
    let force = matches!(op, "apply" | "rename" | "verify");
    let r = root.to_str().context("non UTF-8 root")?;
    let revision = git(root, &["rev-parse", "--show-prefix", "HEAD"]);
    let head = revision.lines().last().unwrap_or("");
    let base = if head.is_empty() {
        r.into()
    } else {
        revision.replace('\n', "/")
    };
    let has_memo: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM memo WHERE root=?)",
        [r],
        |row| row.get(0),
    )?;
    let mut next_check = std::time::Instant::now() + std::time::Duration::from_millis(400);
    let mut previous = c
        .prepare("SELECT path,stamp,blob FROM files WHERE root=?")?
        .query_map([r], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let mut context = BTreeMap::new();
    let mut snapshot = BTreeMap::new();
    let mut parsed = 0;
    let mut reused = 0;
    let mut skipped = vec![];
    let mut seen = HashSet::new();
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_global(false)
        .filter_entry(|e| {
            e.depth() == 0 || !e.file_name().to_str().is_some_and(|p| IGNORED.contains(&p))
        })
        .build();
    for entry in walk {
        if std::time::Instant::now() >= next_check {
            ensure!(lsp::rss() < budget(), "process tree exceeded memory budget");
            next_check = std::time::Instant::now() + std::time::Duration::from_millis(400);
        }
        let e = entry?;
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = e.path();
        let rel = path
            .strip_prefix(root)?
            .to_str()
            .context("non UTF-8 filename")?;
        if config_file(&e.file_name().to_string_lossy()) {
            context.insert(rel.to_owned(), hash(&fs::read(path)?));
        }
        let ext = path.extension().and_then(|v| v.to_str()).unwrap_or("");
        let Some(module) = modules.iter().find(|m| m.extensions.contains(&ext)) else {
            continue;
        };
        let meta = path.metadata()?;
        if meta.len() > 2 * 1024 * 1024 {
            skipped.push(rel.to_owned());
            continue;
        }
        let stamp = format!(
            "5:{}:{}:{}:{}:{}:{}:{}",
            module.id,
            meta.ino(),
            meta.len(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.mtime(),
            meta.mtime_nsec()
        );
        let prior = previous.remove(rel);
        if !force {
            if let Some((old, id)) = &prior {
                if old == &stamp {
                    snapshot.insert(rel.to_owned(), id.clone());
                    reused += 1;
                    continue;
                }
            }
        }
        let bytes = fs::read(path)?;
        let id = format!("5:{}:{}", module.id, hash(&bytes));
        let summary = if let Some(s) = c
            .query_row("SELECT summary FROM blobs WHERE id=?", [&id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            reused += 1;
            s
        } else {
            let Ok(source) = std::str::from_utf8(&bytes) else {
                skipped.push(rel.to_owned());
                if let Some(old) = prior {
                    previous.insert(rel.into(), old);
                }
                continue;
            };
            let facts = parser::parse(module, source)?;
            let mut h = blake3::Hasher::new();
            let mut insert = c.prepare_cached("INSERT INTO facts VALUES(?,?,?,?,?,?,?)")?;
            for f in facts {
                if matches!(
                    f.kind,
                    "definitions"
                        | "calls"
                        | "effect"
                        | "model"
                        | "diagnostics"
                        | "imports"
                        | "imported"
                        | "reexport"
                        | "package"
                        | "default_import"
                        | "coverage"
                ) {
                    h.update(format!("{f:?}").as_bytes());
                }
                insert.execute(params![
                    id, f.kind, f.name, f.owner, f.line, f.col, f.detail
                ])?;
            }
            let sum = h.finalize().to_hex().to_string();
            let mut sha = Sha1::new();
            sha.update(format!("blob {}\0", bytes.len()));
            sha.update(&bytes);
            let oid = format!("{:x}", sha.finalize());
            c.execute("INSERT INTO blobs VALUES(?,?,?)", params![id, sum, oid])?;
            parsed += 1;
            sum
        };
        let old = prior.map(|x| x.1).unwrap_or_default();
        if has_memo
            && !c.query_row(
                "SELECT EXISTS(SELECT 1 FROM blobs WHERE id=? AND summary=?)",
                params![old, summary],
                |row| row.get::<_, bool>(0),
            )?
        {
            for b in [&old, &id] {
                if seen.insert(b.clone()) {
                    invalidate(c, r, b)?;
                }
            }
        }
        c.execute(
            "INSERT OR REPLACE INTO files VALUES(?,?,?,?)",
            params![r, rel, stamp, id],
        )?;
        snapshot.insert(rel.to_owned(), id);
    }
    for (path, (_, id)) in &previous {
        invalidate(c, r, id)?;
        c.execute(
            "DELETE FROM files WHERE root=? AND path=?",
            params![r, path],
        )?;
    }
    skipped.sort();
    let config = hash(&serde_json::to_vec(&(
        5,
        &base,
        context,
        &skipped,
        std::env::var("RUSTUP_TOOLCHAIN").ok(),
        std::env::var("VIRTUAL_ENV").ok(),
    ))?);
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM roots WHERE root=? AND config=?)",
        params![r, config],
        |row| row.get::<_, bool>(0),
    )? {
        c.execute("DELETE FROM memo WHERE root=?", [r])?;
        c.execute(
            "INSERT OR REPLACE INTO roots VALUES(?,?,?)",
            params![r, base, config],
        )?;
        baseline(c, root, &base, head, modules)?;
    }
    if !force && !matches!(op, "index" | "status") {
        return Ok(json!({"skipped":skipped}));
    }
    let delta:i64=c.query_row(
        "SELECT
         (SELECT count(*) FROM files f JOIN blobs t ON t.id=f.blob WHERE root=?1
          AND NOT EXISTS(SELECT 1 FROM baseline b WHERE b.base=?2 AND b.path=f.path AND b.oid=t.oid))
         + (SELECT count(*) FROM baseline b WHERE base=?2
          AND NOT EXISTS(SELECT 1 FROM files f WHERE root=?1 AND f.path=b.path))",
         params![r,base],|row|row.get(0))?;
    let count: i64 = c.query_row("SELECT count(*) FROM blobs", [], |row| row.get(0))?;
    Ok(
        json!({"files":snapshot.len(),"parsed":parsed,"reused":reused,"removed":previous.len(),"skipped":skipped,"base":base,"delta":delta,"blobs_global":count,"generation":hash(&serde_json::to_vec(&(config,snapshot))?)}),
    )
}
