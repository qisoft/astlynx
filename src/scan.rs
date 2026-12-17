//! Cache directory membership only. Every reuse stats the directories, ignore
//! rules, source files and configuration. No event delivery or TTL assumption.
use crate::index::{config_file, git, IGNORED};
use crate::*;
use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};

pub(crate) fn source_walk(root: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_global(false)
        .parents(false)
        .filter_entry(|e| {
            e.depth() == 0 || !e.file_name().to_str().is_some_and(|p| IGNORED.contains(&p))
        })
        .build()
}

type Stamp = (u64, i64, i64, i64, i64);
fn stamp(m: &fs::Metadata) -> Stamp {
    (
        m.ino(),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
    )
}
struct Plan {
    root: PathBuf,
    head: String,
    paths: Vec<PathBuf>,
    guards: Vec<(PathBuf, Option<Stamp>)>,
}
type Entries = Vec<(PathBuf, fs::Metadata)>;
impl Plan {
    fn check(&self) -> Option<Entries> {
        let n = self.paths.len() + self.guards.len();
        let workers = if n < 1024 { 1 } else { 4 };
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..workers)
                .map(|i| {
                    scope.spawn(move || {
                        let mut out = vec![];
                        for j in (i..n).step_by(workers) {
                            if let Some((path, expected)) = self.guards.get(j) {
                                if &fingerprint(path) != expected {
                                    return None;
                                }
                            } else {
                                let path = &self.paths[j - self.guards.len()];
                                let m = path.symlink_metadata().ok()?;
                                if !m.is_file() {
                                    return None;
                                }
                                out.push((path.clone(), m));
                            }
                        }
                        Some(out)
                    })
                })
                .collect();
            let mut entries = Vec::with_capacity(self.paths.len());
            for job in jobs {
                entries.extend(job.join().ok()??);
            }
            Some(entries)
        })
    }
}
fn fingerprint(p: &Path) -> Option<Stamp> {
    p.symlink_metadata().ok().as_ref().map(stamp)
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Arc<Plan>>>);
impl Cache {
    pub fn entries(
        &self,
        root: &Path,
        head: &str,
        modules: &[languages::Language],
        force: bool,
    ) -> Result<Entries> {
        if !force {
            let plan = self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|p| p.root == root && p.head == head)
                .cloned();
            if let Some(entries) = plan.and_then(|p| p.check()) {
                return Ok(entries);
            }
        }
        let mut guards = BTreeMap::new();
        let mut files = BTreeMap::new();
        let relevant = |p: &Path| {
            config_file(
                p.file_name().and_then(|v| v.to_str()).unwrap_or_default(),
                modules,
            ) || p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| languages::find(modules, e).is_some_and(|m| m.parses()))
        };
        for name in ["index", "info/exclude"] {
            let rel = git(root, &["rev-parse", "--git-path", name]);
            if !rel.is_empty() {
                let p = root.join(rel);
                guards.insert(p.clone(), fingerprint(&p));
            }
        }
        let walk = source_walk(root);
        for entry in walk {
            let entry = entry?;
            let path = entry.path();
            let Some(t) = entry.file_type() else { continue };
            if t.is_dir() {
                guards.insert(path.to_owned(), Some(stamp(&path.symlink_metadata()?)));
                for name in [".gitignore", ".ignore"] {
                    let p = path.join(name);
                    if let Some(s) = fingerprint(&p) {
                        guards.insert(p, Some(s));
                    }
                }
            } else if t.is_file() && relevant(path) {
                files.insert(path.to_owned(), path.symlink_metadata()?);
            }
        }
        // Git ignore patterns do not untrack files. Include tracked sources
        // even in ignored directories, without following directory symlinks.
        if root.join(".git").exists() || !git(root, &["rev-parse", "--git-dir"]).is_empty() {
            let tracked = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["-c", "core.fsmonitor=false"])
                .args(["ls-files", "-z", "--cached", "--", "."])
                .output()?;
            ensure!(tracked.status.success(), "cannot enumerate tracked paths");
            for rel in std::str::from_utf8(&tracked.stdout)?.split_terminator('\0') {
                if rel.split('/').any(|p| IGNORED.contains(&p)) {
                    continue;
                }
                let path = root.join(rel);
                if !relevant(&path) || files.contains_key(&path) {
                    continue;
                }
                let mut parent = root.to_owned();
                let mut safe = true;
                for part in Path::new(rel).parent().unwrap().iter() {
                    parent.push(part);
                    if !parent.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                        safe = false;
                        break;
                    }
                    guards.insert(parent.clone(), fingerprint(&parent));
                }
                if safe {
                    match path.symlink_metadata() {
                        Ok(m) if m.is_file() => {
                            files.insert(path, m);
                        }
                        _ => {
                            guards.insert(path.clone(), fingerprint(&path));
                        }
                    }
                }
            }
        }
        let plan = Arc::new(Plan {
            root: root.into(),
            head: head.into(),
            paths: files.keys().cloned().collect(),
            guards: guards.into_iter().collect(),
        });
        let mut plans = self.0.lock().unwrap();
        plans.retain(|p| p.root != root);
        plans.push_back(plan);
        while plans.len() > 12
            || plans
                .iter()
                .map(|p| p.paths.len() + p.guards.len())
                .sum::<usize>()
                > 180_000
        {
            plans.pop_front();
        }
        Ok(files.into_iter().collect())
    }
}
