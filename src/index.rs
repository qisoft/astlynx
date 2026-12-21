use crate::*;
use rusqlite::{params, Connection};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::MetadataExt;

pub fn open(home: &Path) -> Result<Connection> {
    let mut c = Connection::open(home.join("ledger-v1.sqlite"))?;
    c.busy_timeout(std::time::Duration::from_secs(90))?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA cache_size=-8192; PRAGMA temp_store=FILE;
 CREATE TABLE IF NOT EXISTS library_units(id TEXT PRIMARY KEY,data BLOB);
 CREATE TABLE IF NOT EXISTS library_refs(root TEXT,id TEXT,PRIMARY KEY(root,id));
 CREATE TABLE IF NOT EXISTS files(root TEXT,path TEXT,stamp TEXT,blob TEXT,PRIMARY KEY(root,path));
 CREATE INDEX IF NOT EXISTS by_blob ON files(root,blob);
 CREATE TABLE IF NOT EXISTS baseline(base TEXT,path TEXT,oid TEXT,PRIMARY KEY(base,path));
 CREATE TABLE IF NOT EXISTS watched(root TEXT PRIMARY KEY,token TEXT);
 CREATE TABLE IF NOT EXISTS roots(root TEXT PRIMARY KEY,base TEXT,config TEXT);
 CREATE TABLE IF NOT EXISTS memo(root TEXT,name TEXT,result TEXT,PRIMARY KEY(root,name));
 CREATE TABLE IF NOT EXISTS deps(root TEXT,name TEXT,target TEXT,PRIMARY KEY(root,target,name));",
    )?;
    if c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 0 {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 0 {
            // Use an explicit INTEGER PRIMARY KEY so VACUUM cannot renumber facts.
            // Keep the content digest for sharing and file generations.
            let legacy = tx.table_exists(None, "blobs")?;
            if legacy {
                tx.execute_batch(
                    "ALTER TABLE blobs RENAME TO old_blobs;
                ALTER TABLE facts RENAME TO old_facts;
                DROP INDEX IF EXISTS by_name; DROP INDEX IF EXISTS by_owner;",
                )?;
            }
            tx.execute_batch("CREATE TABLE blobs(seq INTEGER PRIMARY KEY,id TEXT UNIQUE,summary TEXT,oid TEXT);
                CREATE TABLE facts(blob INTEGER,kind TEXT,name TEXT,owner TEXT,line INT,col INT,detail TEXT);")?;
            if legacy {
                tx.execute_batch("INSERT INTO blobs(id,summary,oid) SELECT id,summary,oid FROM old_blobs;
                    INSERT INTO facts SELECT b.seq,t.kind,t.name,t.owner,t.line,t.col,t.detail FROM old_facts t JOIN blobs b ON b.id=t.blob;
                    DROP TABLE old_facts; DROP TABLE old_blobs;
                    DELETE FROM memo; DELETE FROM deps;")?;
            }
            tx.execute_batch(
                "CREATE INDEX by_name ON facts(kind,name,blob);
                CREATE INDEX by_owner ON facts(blob,owner,kind) WHERE kind!='references';
                PRAGMA user_version=1;",
            )?;
        }
        tx.commit()?;
    }
    Ok(c)
}
pub fn compact(c: &Connection) -> Result<Value> {
    let bytes = || {
        c.query_row(
            "SELECT page_count*page_size FROM pragma_page_count(),pragma_page_size()",
            [],
            |row| row.get::<_, u64>(0),
        )
    };
    let before = bytes()?;
    c.execute_batch("VACUUM")?;
    let after = bytes()?;
    let busy = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        r.get::<_, bool>(0)
    })?;
    Ok(
        json!({"scope":"shared database","before_bytes":before,"after_bytes":after,"checkpoint_busy":busy}),
    )
}

pub(crate) fn git(root: &Path, args: &[&str]) -> String {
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
    for table in ["watched", "files", "roots", "memo", "deps", "library_refs"] {
        c.execute(&format!("DELETE FROM {table} WHERE root=?"), [r])?;
    }
    c.execute_batch(
        "DELETE FROM library_units WHERE id NOT IN (SELECT id FROM library_refs);
 DELETE FROM baseline WHERE base NOT IN (SELECT base FROM roots);
 DELETE FROM blobs WHERE id NOT IN (SELECT blob FROM files);
 DELETE FROM facts WHERE blob NOT IN (SELECT seq FROM blobs);",
    )?;
    Ok(())
}
fn invalidate(c: &Connection, r: &str, blob: &str) -> Result<()> {
    // A changed export may affect any imported name.
    c.execute("DELETE FROM memo WHERE root=?1 AND EXISTS(SELECT 1 FROM facts WHERE blob=(SELECT seq FROM blobs WHERE id=?2) AND kind!='references' AND kind='reexport')",params![r,blob])?;
    c.execute("DELETE FROM memo WHERE root=?1 AND name IN (SELECT name FROM deps WHERE root=?1 AND target IN (SELECT name FROM facts INDEXED BY by_owner WHERE blob=(SELECT seq FROM blobs WHERE id=?2) AND kind!='references' AND kind='definitions'))",params![r,blob])?;
    Ok(())
}
pub(crate) fn config_file(name: &str, modules: &[languages::Language]) -> bool {
    matches!(name, ".astlynx.json" | ".semledger.json")
        || modules.iter().any(|module| {
            module
                .package
                .meta
                .config_files
                .iter()
                .any(|pattern| match pattern.split_once('*') {
                    Some((prefix, suffix)) => name
                        .strip_prefix(prefix)
                        .is_some_and(|tail| tail.ends_with(suffix)),
                    None => name == pattern,
                })
        })
}
pub(crate) const IGNORED: &[&str] = &[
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
    modules: &[languages::Language],
) -> Result<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM baseline WHERE base=?)",
        [base],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    if head.is_empty() {
        c.execute("INSERT INTO baseline SELECT ?1,f.path,b.oid FROM files f JOIN blobs b ON b.id=f.blob WHERE f.root=?2",params![base,root.to_str().context("non UTF-8 root")?])?;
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
        if languages::find(modules, ext).is_some_and(|m| m.parses()) {
            let oid = meta.split_whitespace().last().context("missing oid")?;
            insert.execute(params![base, path, oid])?;
        }
    }
    Ok(())
}
pub fn refresh(
    ledger: &Ledger,
    c: &Connection,
    root: &Path,
    modules: &[languages::Language],
    op: &str,
    watched: bool,
) -> Result<(Value, Arc<bindings::Paths>)> {
    let verify = matches!(op, "apply" | "rename" | "verify");
    let force = verify || op == "handle";
    let r = root.to_str().context("non UTF-8 root")?;
    let revision = git(root, &["rev-parse", "--show-prefix", "HEAD"]);
    let head = revision.lines().last().unwrap_or("");
    let base = if head.is_empty() {
        r.into()
    } else {
        revision.replace('\n', "/")
    };
    let registry = hash(&serde_json::to_vec(
        &modules.iter().map(|m| &m.key).collect::<Vec<_>>(),
    )?);
    let baseline_key = format!("{base}:{registry}");
    let ticket = if watched {
        if let Some((mut status, paths)) = ledger.watches.lookup(c, r, &baseline_key)? {
            status["refresh"] = json!("watch-hit");
            status["scan_us"] = json!(0);
            return Ok((status, paths));
        }
        watch::Ticket::arm(root)
    } else {
        None
    };
    let before = c.total_changes();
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
    let mut inputs = bindings::Inputs::default();
    let mut snapshot = BTreeMap::new();
    let mut parsed = 0;
    let mut reused = 0;
    let mut skipped = vec![];
    let mut seen = HashSet::new();
    let mut added_path = false;
    let start = std::time::Instant::now();
    let entries = ledger
        .scans
        .entries(root, &baseline_key, modules, force || watched)?;
    let scan_us = start.elapsed().as_micros();
    let memory = memory::Budget::for_files(entries.len());
    for (path, meta) in entries {
        if std::time::Instant::now() >= next_check {
            memory.check(lsp::rss(), "index")?;
            next_check = std::time::Instant::now() + std::time::Duration::from_millis(400);
        }
        let rel = path
            .strip_prefix(root)?
            .to_str()
            .context("non UTF-8 filename")?;
        if config_file(&path.file_name().unwrap().to_string_lossy(), modules) {
            let bytes = fs::read(&path)?;
            inputs.observe(rel, &bytes);
            context.insert(rel.to_owned(), hash(&bytes));
        }
        let ext = path.extension().and_then(|v| v.to_str()).unwrap_or("");
        let Some(module) = languages::find(modules, ext).filter(|m| m.parses()) else {
            continue;
        };

        if meta.len() > 2 * 1024 * 1024 {
            skipped.push(rel.to_owned());
            continue;
        }
        let stamp = format!(
            "6:{}:{}:{}:{}:{}:{}:{}",
            module.key,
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
        let bytes = fs::read(&path)?;
        let id = blob_id(module, &bytes);
        // Handle reads still hash the file, but unchanged rows need no writes
        // or watch invalidation.
        if op == "handle"
            && prior
                .as_ref()
                .is_some_and(|(old, blob)| *old == stamp && *blob == id)
        {
            snapshot.insert(rel.to_owned(), id);
            continue;
        }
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
            let facts = module
                .parse(source)
                .with_context(|| format!("parsing {rel}"))?;
            let sum = store_blob(c, &id, &bytes, facts)?;
            parsed += 1;
            sum
        };
        added_path |= prior.is_none();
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
    if has_memo && (added_path || !previous.is_empty()) {
        // A newly competing file can change resolution without declaring
        // the symbol itself (e.g. lib.js beside lib.ts).
        c.execute("DELETE FROM memo WHERE root=?1 AND name IN (SELECT name FROM deps WHERE root=?1 AND target='<module-paths>')",[r])?;
    }
    for (path, (_, id)) in &previous {
        invalidate(c, r, id)?;
        c.execute(
            "DELETE FROM files WHERE root=? AND path=?",
            params![r, path],
        )?;
    }
    skipped.sort();
    let paths = Arc::new(inputs.resolve(root, &mut context)?);
    let config = hash(&serde_json::to_vec(&(
        7,
        &baseline_key,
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
            params![r, baseline_key, config],
        )?;
        baseline(c, root, &baseline_key, head, modules)?;
    }
    if c.total_changes() != before {
        c.execute("DELETE FROM watched WHERE root=?", [r])?;
    }
    let summary = verify || matches!(op, "index" | "status");
    if !summary && !watched && !matches!(op, "batch" | "handle") {
        return Ok((json!({"skipped":skipped}), paths));
    }
    let generation = hash(&serde_json::to_vec(&(config, &snapshot))?);
    if !summary {
        let mode = if ticket.is_some() {
            "watch-scan"
        } else if watched {
            "fallback"
        } else {
            "scan"
        };
        let status =
            json!({"skipped":skipped,"generation":generation,"scan_us":scan_us,"refresh":mode});
        if let Some(ticket) = ticket {
            ledger
                .watches
                .publish(c, r, baseline_key, &status, paths.clone(), ticket)?;
        }
        return Ok((status, paths));
    }
    let delta = if !head.is_empty() {
        // Git accounts for checkout-specific EOL rules. Never invoke diff
        // drivers or text conversion. Count working tree paths once.
        let diff = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--relative",
                "--name-only",
                "-z",
                head,
                "--",
                ".",
            ])
            .output()?;
        ensure!(diff.status.success(), "cannot compare sources with HEAD");
        let mut changed = HashSet::new();
        for path in std::str::from_utf8(&diff.stdout)?.split_terminator('\0') {
            if !path.split('/').any(|p| IGNORED.contains(&p))
                && Path::new(path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| languages::find(modules, e).is_some_and(|m| m.parses()))
            {
                changed.insert(path.to_owned());
            }
        }
        let mut added = c.prepare(
            "SELECT path FROM files WHERE root=?1 EXCEPT SELECT path FROM baseline WHERE base=?2",
        )?;
        for entry in added.query_map(params![r, baseline_key], |r| r.get::<_, String>(0))? {
            changed.insert(entry?);
        }
        changed.len() as i64
    } else {
        c.query_row(
        "SELECT
         (SELECT count(*) FROM files f JOIN blobs t ON t.id=f.blob WHERE root=?1
          AND NOT EXISTS(SELECT 1 FROM baseline b WHERE b.base=?2 AND b.path=f.path AND b.oid=t.oid))
         + (SELECT count(*) FROM baseline b WHERE base=?2
          AND NOT EXISTS(SELECT 1 FROM files f WHERE root=?1 AND f.path=b.path))",
         params![r,baseline_key],|row|row.get::<_,i64>(0))?
    };
    let count: i64 = c.query_row("SELECT count(*) FROM blobs", [], |row| row.get(0))?;
    Ok((
        json!({"memory":memory,"files":snapshot.len(),"parsed":parsed,"reused":reused,"removed":previous.len(),"skipped":skipped,"base":base,"delta":delta,"blobs_global":count,"generation":generation}),
        paths,
    ))
}

pub(crate) fn blob_id(module: &languages::Language, bytes: &[u8]) -> String {
    format!("6:{}:{}", module.key, hash(bytes))
}

pub(crate) fn store_blob(
    c: &Connection,
    id: &str,
    bytes: &[u8],
    facts: Vec<parser::Fact>,
) -> Result<String> {
    let mut h = blake3::Hasher::new();
    c.execute("INSERT INTO blobs(id) VALUES(?)", [id])?;
    let seq = c.last_insert_rowid();
    let mut insert = c.prepare_cached("INSERT INTO facts VALUES(?,?,?,?,?,?,?)")?;
    for f in facts {
        if matches!(
            f.kind,
            "definitions"
                | "calls"
                | "effect"
                | "model"
                | "behavior"
                | "boundary"
                | "parameter_call"
                | "library_model"
                | "diagnostics"
                | "imports"
                | "imported"
                | "reexport"
                | "published"
                | "package"
                | "default_import"
                | "coverage"
        ) {
            h.update(format!("{f:?}").as_bytes());
        }
        insert.execute(params![
            seq, f.kind, f.name, f.owner, f.line, f.col, f.detail
        ])?;
    }
    let sum = h.finalize().to_hex().to_string();
    let mut sha = Sha1::new();
    sha.update(format!("blob {}\0", bytes.len()));
    sha.update(bytes);
    let oid = format!("{:x}", sha.finalize());
    c.execute(
        "UPDATE blobs SET summary=?,oid=? WHERE seq=?",
        params![sum, oid, seq],
    )?;
    Ok(sum)
}
