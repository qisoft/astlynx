//! An opt-in hint. Arm before scanning and never clear the dirty bit, so a
//! change during discovery cannot be acknowledged by publishing the snapshot.
use crate::*;
use rusqlite::Connection;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const RECONCILE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Snapshot>>);

struct Snapshot {
    root: String,
    baseline: String,
    token: String,
    status: Value,
    paths: Arc<bindings::Paths>,
    ticket: Ticket,
}

pub(crate) struct Ticket {
    started: Instant,
    dirty: Arc<AtomicBool>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    _watcher: notify::RecommendedWatcher,
}

impl Ticket {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn arm(root: &Path) -> Option<Self> {
        use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
        let dirty = Arc::new(AtomicBool::new(false));
        let flag = dirty.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event| record(&flag, event),
            Config::default().with_follow_symlinks(false),
        )
        .ok()?;
        watcher.watch(root, RecursiveMode::Recursive).ok()?;
        Some(Self {
            started: Instant::now(),
            dirty,
            _watcher: watcher,
        })
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn arm(_: &Path) -> Option<Self> {
        None
    }

    fn valid(&self) -> bool {
        self.started.elapsed() < RECONCILE && !self.dirty.load(Ordering::Acquire)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn record(dirty: &AtomicBool, event: notify::Result<notify::Event>) {
    use notify::{
        event::{AccessKind, AccessMode},
        EventKind,
    };
    // Linux reports reads by our own scanner. Invalidate on everything
    // else, including close-after-write, queue overflow and backend errors.
    if !matches!(event, Ok(ref e) if !e.need_rescan() && matches!(e.kind,
        EventKind::Access(AccessKind::Read | AccessKind::Open(_) | AccessKind::Close(AccessMode::Read))
    )) {
        dirty.store(true, Ordering::Release);
    }
}

impl Cache {
    pub fn lookup(
        &self,
        c: &Connection,
        root: &str,
        baseline: &str,
    ) -> Result<Option<(Value, Arc<bindings::Paths>)>> {
        // Check a random token in this transaction. A concurrent refresh,
        // rollback, clean or different Ledger must never pair an old
        // generation with a different SQLite path map.
        let token = c
            .query_row("SELECT token FROM watched WHERE root=?", [root], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        let mut cache = self.0.lock().unwrap();
        cache.retain(|s| s.ticket.valid());
        Ok(cache
            .iter()
            .find(|s| {
                s.root == root
                    && s.baseline == baseline
                    && Some(&s.token) == token.as_ref()
                    && s.ticket.valid()
            })
            .map(|s| (s.status.clone(), s.paths.clone())))
    }

    pub fn publish(
        &self,
        c: &Connection,
        root: &str,
        baseline: String,
        status: &Value,
        paths: Arc<bindings::Paths>,
        ticket: Ticket,
    ) -> Result<()> {
        if !ticket.valid() {
            return Ok(());
        }
        let token = c.query_row(
            "INSERT OR REPLACE INTO watched VALUES(?,hex(randomblob(16))) RETURNING token",
            [root],
            |r| r.get(0),
        )?;
        let mut cache = self.0.lock().unwrap();
        cache.retain(|s| s.root != root && s.ticket.valid());
        cache.push_back(Snapshot {
            root: root.into(),
            baseline,
            token,
            status: status.clone(),
            paths,
            ticket,
        });
        while cache.len() > 4 {
            cache.pop_front();
        }
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use notify::{
        event::{AccessKind, Flag},
        Event, EventKind,
    };

    #[test]
    fn loss_and_errors_invalidate_even_without_a_path() {
        for event in [
            Ok(Event::new(EventKind::Access(AccessKind::Read)).set_flag(Flag::Rescan)),
            Err(notify::Error::generic("dropped")),
        ] {
            let flag = AtomicBool::new(false);
            record(&flag, event);
            assert!(flag.load(Ordering::Acquire));
        }
    }

    #[test]
    fn expired_ticket_cannot_skip_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let mut ticket = Ticket::arm(dir.path()).unwrap();
        ticket.started -= RECONCILE;
        assert!(!ticket.valid());
    }
}
