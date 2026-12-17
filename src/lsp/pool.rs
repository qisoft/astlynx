//! One serialized worker per Ledger. A checked-out session is never visible to
//! another request. Only a successful, opted-in query can put it back.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::sync::{MutexGuard, OnceLock};

const IDLE: Duration = Duration::from_secs(30);
const LIFETIME: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(crate) struct Pool {
    slot: Arc<Mutex<Option<Entry>>>,
    reaper: OnceLock<()>,
}

pub(super) struct Document<'a> {
    pub root: &'a Path,
    pub path: &'a Path,
    pub lang: &'a str,
    pub provider: &'a Provider,
    pub cmd: &'a Path,
    pub wait_ms: u64,
    pub memory: memory::Budget,
}

pub(crate) struct Entry {
    key: blake3::Hash,
    session: Session,
    born: Instant,
    last_used: Instant,
}

impl Entry {
    fn alive(&mut self) -> bool {
        self.last_used.elapsed() < IDLE
            && self.born.elapsed() < LIFETIME
            && matches!(self.session.client.child.try_wait(), Ok(None))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // The reaper may briefly hold a strong reference during daemon stop.
        if let Ok(mut slot) = self.slot.lock() {
            *slot = None;
        }
    }
}

impl Pool {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, Option<Entry>>> {
        self.slot
            .lock()
            .map_err(|_| anyhow::anyhow!("worker unavailable"))
    }

    // Keep requests out while an approved edit is being persisted, even on a
    // partial write failure. A nested root could share the edited paths.
    pub(crate) fn invalidate(&self) -> Result<MutexGuard<'_, Option<Entry>>> {
        let mut slot = self.lock()?;
        *slot = None;
        Ok(slot)
    }

    fn reap_idle(&self) {
        self.reaper.get_or_init(|| {
            let weak = Arc::downgrade(&self.slot);
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(slot) = weak.upgrade() else { break };
                if let Ok(mut entry) = slot.try_lock() {
                    if entry.as_mut().is_some_and(|e| !e.alive()) {
                        *entry = None;
                    }
                };
            });
        });
    }

    pub(super) fn query(
        &self,
        slot: &mut Option<Entry>,
        mut doc: Document<'_>,
        q: &Value,
    ) -> Result<Value> {
        let old = slot.take();
        let options = options(doc.root, doc.provider, doc.cmd, &mut doc.memory)?;
        // Push diagnostics may only arrive once after didOpen.
        let reuse = q["reuse_lsp"] == true && q["method"] != "diagnostics";
        let key = if reuse {
            fingerprint(&doc, &options).ok()
        } else {
            None
        };
        let mut cached = old.filter(|e| Some(e.key) == key);
        let uri = Url::from_file_path(doc.path).unwrap();
        if let Some(entry) = &mut cached {
            let client = &entry.session.client;
            // The open buffer may shadow on-disk contents, even if file
            // timestamps have insufficient resolution to show a change.
            let stale = client.uri == uri.as_str()
                && client.source_hash != Some(blake3::hash(&fs::read(doc.path)?));
            if stale || !entry.alive() {
                cached = None;
            }
        }
        let reused = cached.is_some();
        let (mut session, born) = if let Some(mut entry) = cached {
            let c = &mut entry.session.client;
            c.deadline = Instant::now() + Duration::from_secs(60);
            c.reference_requests = 0;
            c.peak = 0;
            c.memory = doc.memory;
            c.diagnostics = None;
            (entry.session, entry.born)
        } else {
            let born = Instant::now();
            (
                start(doc.root, doc.provider, doc.cmd, options, doc.memory)?,
                born,
            )
        };
        let client = &mut session.client;
        let same = reused && client.uri == uri.as_str();
        if !same {
            open_document(client, doc.path, doc.lang, key.is_some())?;
        }
        let mut answer = super::query(
            &mut session,
            doc.lang,
            q,
            doc.provider,
            if same { 0 } else { doc.wait_ms },
        )?;
        if q["reuse_lsp"] == true {
            answer["lsp_reused"] = json!(reused);
        }
        if let Some(key) = key.filter(|_| session.client.reusable && born.elapsed() < LIFETIME) {
            self.reap_idle();
            *slot = Some(Entry {
                key,
                session,
                born,
                last_used: Instant::now(),
            });
        }
        Ok(answer)
    }
}

// Include ignored files and installed dependencies as well as parser sources.
// Bound both work and retained state. Any incomplete scan forces a cold call.
fn fingerprint(doc: &Document<'_>, options: &Value) -> Result<blake3::Hash> {
    ensure!(
        !doc.path
            .strip_prefix(doc.root)?
            .iter()
            .any(|name| name == ".git"),
        "excluded document"
    );
    let mut hash = blake3::Hasher::new();
    hash.update(&serde_json::to_vec(&(
        doc.root,
        doc.lang,
        doc.provider,
        doc.cmd,
        options,
        doc.wait_ms,
        doc.memory.tree_mib,
    ))?);
    let mut stamp = |path: &Path| -> Result<()> {
        let meta = path.symlink_metadata()?;
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        for n in [
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
        ] {
            hash.update(&n.to_le_bytes());
        }
        Ok(())
    };
    stamp(&doc.cmd.canonicalize()?)?;
    let until = Instant::now() + Duration::from_secs(2);
    let walk = ignore::WalkBuilder::new(doc.root)
        .standard_filters(false)
        .follow_links(false)
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git")
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    for (i, entry) in walk.enumerate() {
        ensure!(
            i < 500_000 && Instant::now() < until,
            "workspace scan limit"
        );
        let entry = entry?;
        if entry.file_type().is_some_and(|t| t.is_symlink()) {
            let target = entry.path().canonicalize()?;
            let relative = target.strip_prefix(doc.root)?;
            ensure!(
                !relative.iter().any(|name| name == ".git"),
                "excluded link target"
            );
        }
        stamp(entry.path())?;
    }
    Ok(hash.finalize())
}

#[test]
fn reuse_requires_the_same_process_limit_and_effective_options() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("a.ts");
    fs::write(&file, "")?;
    let mut doc = Document {
        root: dir.path(),
        path: &file,
        lang: "typescript",
        provider: &serde_json::from_value(json!({"command":"tsserver"}))?,
        cmd: &std::env::current_exe()?,
        wait_ms: 150,
        memory: memory::Budget::for_files(1),
    };
    doc.memory.tree_mib = 4096;
    let options = json!({"maxTsServerMemory": 1024});
    let key = fingerprint(&doc, &options)?;
    assert_eq!(key, fingerprint(&doc, &options)?);
    assert_ne!(key, fingerprint(&doc, &json!({"maxTsServerMemory": 2048}))?);
    doc.memory.tree_mib = 3072;
    assert_ne!(key, fingerprint(&doc, &options)?);
    Ok(())
}
