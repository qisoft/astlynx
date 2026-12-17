//! Per-request memory policy. Never mutate the daemon environment or provider registry.
use crate::*;
use std::io::Read;
use std::sync::mpsc;

const BASE: u64 = 2048;
const MEDIUM: usize = 2_500;
const LARGE: usize = 10_000;

fn explicit() -> Option<u64> {
    std::env::var("ASTLYNX_MIB")
        .or_else(|_| std::env::var("SEMLEDGER_MIB"))
        .ok()
        .and_then(|v| v.parse().ok())
}

/// Base process-tree limit before workspace and host sizing.
pub fn budget() -> u64 {
    explicit().unwrap_or(BASE)
}

#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct Budget {
    pub tree_mib: u64,
    source: &'static str,
    #[serde(skip)]
    target: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tsserver_mib: Option<u64>,
}

fn exhausted(message: String) -> anyhow::Error {
    std::io::Error::new(std::io::ErrorKind::OutOfMemory, message).into()
}

pub fn exhausted_budget(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::OutOfMemory)
}

impl Budget {
    fn choose(files: usize, limit: Option<u64>, ceiling: Option<u64>) -> Self {
        let target = match files {
            LARGE.. => 10240,
            MEDIUM.. => 5120,
            _ => BASE,
        };
        let adaptive = target.min(ceiling.unwrap_or(BASE));
        let (tree_mib, source) = match limit {
            Some(mib) => (mib, "environment"),
            None if target > BASE && ceiling.is_none() => (BASE, "pressure_or_unknown"),
            None if adaptive < target => (adaptive, "host_limited"),
            None if adaptive > BASE => (adaptive, "adaptive"),
            None => (BASE, "default"),
        };
        Self {
            tree_mib,
            source,
            target,
            tsserver_mib: None,
        }
    }

    pub fn for_files(files: usize) -> Self {
        let limit = explicit();
        let ceiling = if limit.is_none() {
            host_ceiling()
        } else {
            None
        };
        Self::choose(files, limit, ceiling)
    }

    // Direct semantic calls don't need an index. Bound the estimate, honor
    // ignore rules and stop once another file cannot change the tier.
    pub fn estimate(root: &Path, modules: &[languages::Language]) -> Self {
        let files = scan::source_walk(root)
            .take(100_000)
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .filter_map(|e| {
                let ext = e.path().extension()?.to_str()?;
                languages::find(modules, ext)
            })
            .take(LARGE)
            .count();
        Self::for_files(files)
    }

    pub fn configure_ts(&mut self, options: &mut Value, node_options: &str) {
        if let Some(heap) = options.get("maxTsServerMemory") {
            self.tsserver_mib = heap.as_u64();
            return;
        }
        let flags = node_options.replace('_', "-");
        if flags.contains("--max-old-space-size") || flags.contains("--max-heap-size") {
            return;
        }
        // Leave at least a fifth for the index, wrapper, other V8 spaces and helpers.
        let allowance = self.tree_mib.min(self.target);
        if allowance > BASE {
            let heap = allowance * 4 / 5;
            options["maxTsServerMemory"] = json!(heap);
            self.tsserver_mib = Some(heap);
        }
    }

    pub fn check(&self, peak: u64, phase: &str) -> Result<()> {
        if peak >= self.tree_mib {
            return Err(exhausted(format!(
            "{phase} process tree exceeded memory budget (RSS {peak} MiB, limit {} MiB, {}). Narrow the root or restart the daemon with a higher ASTLYNX_MIB if RAM permits",
            self.tree_mib, self.source)));
        }
        Ok(())
    }

    pub fn oom(&self, signal: &str, peak: u64) -> anyhow::Error {
        let heap = self.tsserver_mib.map_or_else(
            || "provider default or environment".into(),
            |m| format!("{m} MiB"),
        );
        exhausted(format!("language server out of memory ({signal}, tree limit {} MiB, {}, sampled peak {peak} MiB, heap {heap}). Narrow the project or check provider heap settings (maxTsServerMemory for tsserver) and restart with sufficient ASTLYNX_MIB if RAM permits", self.tree_mib, self.source))
    }
}

#[cfg(target_os = "macos")]
fn host_ceiling() -> Option<u64> {
    let mut pressure: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&pressure);
    // SAFETY: sysctl receives a NUL-terminated key and a writable int of the indicated size.
    unsafe {
        if libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            std::ptr::addr_of_mut!(pressure).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
            || pressure != 1
        {
            return None;
        }
        let pages = u64::try_from(libc::sysconf(libc::_SC_PHYS_PAGES)).ok()?;
        let size = u64::try_from(libc::sysconf(libc::_SC_PAGESIZE)).ok()?;
        Some(pages.checked_mul(size)? / (4 * 1024 * 1024))
    }
}

#[cfg(target_os = "linux")]
fn host_ceiling() -> Option<u64> {
    linux_ceiling(
        &fs::read_to_string("/proc/meminfo").ok()?,
        &fs::read_to_string("/proc/self/cgroup").ok()?,
        Path::new("/sys/fs/cgroup"),
    )
}

#[cfg(any(target_os = "linux", test))]
fn linux_ceiling(info: &str, groups: &str, root: &Path) -> Option<u64> {
    let mib = |key| -> Option<u64> {
        Some(
            info.lines()
                .find_map(|s| s.strip_prefix(key))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                / 1024,
        )
    };
    let mut ceiling = (mib("MemTotal:")? / 4).min(mib("MemAvailable:")? / 2);
    // Inspect the unified hierarchy up to the mount, including parent quotas.
    if groups.lines().any(|s| {
        s.split(':')
            .nth(1)
            .is_some_and(|controllers| controllers.split(',').any(|c| c == "memory"))
    }) {
        return None;
    }
    let group = groups.lines().find_map(|s| s.strip_prefix("0::/"))?;
    if group.contains("..") || !root.join(group).is_dir() {
        return None;
    }
    for path in root
        .join(group)
        .ancestors()
        .take_while(|p| p.starts_with(root))
    {
        let max = path.join("memory.max");
        if !max.try_exists().ok()? {
            if path != root {
                return None;
            }
            continue;
        }
        let value = fs::read_to_string(max).ok()?;
        if value.trim() != "max" {
            let limit = value.trim().parse::<u64>().ok()?;
            let current = fs::read_to_string(path.join("memory.current"))
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()?;
            ceiling = ceiling.min((limit / 4).min(limit.saturating_sub(current) / 2) >> 20);
        }
    }
    Some(ceiling)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn host_ceiling() -> Option<u64> {
    None
}

// Only forward known signatures. Logs can contain source text and secrets.
fn signature(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    [
        "FatalProcessOutOfMemory",
        "heap out of memory",
        "reached heap limit",
        "OutOfMemoryError",
        "fatal error: out of memory",
        "memory allocation failed",
    ]
    .into_iter()
    .find(|s| lower.contains(&s.to_ascii_lowercase()))
}

pub fn notification(v: &Value) -> Option<&'static str> {
    match v["method"].as_str() {
        Some("window/logMessage" | "window/showMessage") if v["params"]["type"] == 1 => {
            signature(v["params"]["message"].as_str()?)
        }
        None => signature(v["error"]["message"].as_str()?),
        _ => None,
    }
}

pub fn stderr(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<&'static str> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // No unbounded lines. Keep enough overlap for a split signature.
        let mut buf = [0; 4096];
        let mut kept = 0;
        while let Ok(n) = stream.read(&mut buf[kept..]) {
            if n == 0 {
                break;
            }
            let end = kept + n;
            if let Some(signal) = signature(&String::from_utf8_lossy(&buf[..end])) {
                let _ = tx.send(signal);
                break;
            }
            kept = end.min(64);
            buf.copy_within(end - kept..end, 0);
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizing_is_bounded_and_respects_overrides() {
        let host = Some(48 * 1024 / 4);
        for (files, cap, ceiling, tree, heap) in [
            (2499, None, host, BASE, None),
            (2500, None, host, 5120, Some(4096)),
            (15823, None, host, 10240, Some(8192)),
            (15823, None, Some(3840), 3840, Some(3072)),
            (15823, None, Some(512), 512, None),
            (1, None, Some(256), 256, None),
            (1, None, Some(0), 0, None),
            (15823, None, None, BASE, None),
            (15823, Some(1024), host, 1024, None),
            (15823, Some(4096), host, 4096, Some(3276)),
            (1, Some(10240), host, 10240, None),
        ] {
            let mut budget = Budget::choose(files, cap, ceiling);
            assert_eq!(budget.tree_mib, tree);
            let mut options = json!({});
            budget.configure_ts(&mut options, "");
            assert_eq!(
                options.get("maxTsServerMemory"),
                heap.map(Value::from).as_ref()
            );
        }
        assert_eq!(
            Budget::choose(LARGE, None, None).source,
            "pressure_or_unknown"
        );
        assert_eq!(
            Budget::choose(LARGE, None, Some(4096)).source,
            "host_limited"
        );
        let mut budget = Budget::choose(LARGE, None, host);
        let mut options = json!({});
        budget.configure_ts(&mut options, "--max_old_space_size=512");
        assert_eq!(options, json!({}));
        budget.configure_ts(&mut options, "--max-heap-size=512");
        assert_eq!(options, json!({}));
        options["maxTsServerMemory"] = json!(1000);
        budget.configure_ts(&mut options, "");
        assert_eq!(options["maxTsServerMemory"], 1000);
        assert_eq!(budget.tsserver_mib, Some(1000));
        let error = budget.check(10240, "index").unwrap_err().to_string();
        assert!(
            error.contains("index") && error.contains("10240 MiB") && error.contains("ASTLYNX_MIB")
        );
    }

    #[test]
    fn linux_respects_remaining_memory_and_parent_quota() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let info = "MemTotal: 67108864 kB\nMemAvailable: 16777216 kB";
        fs::create_dir_all(root.join("a/b"))?;
        fs::write(root.join("a/b/memory.max"), "max\n")?;
        fs::write(root.join("a/memory.max"), "max\n")?;
        let ceiling = || linux_ceiling(info, "0::/a/b", root);
        assert_eq!(ceiling(), Some(8192));
        fs::write(root.join("a/memory.max"), (16_u64 << 30).to_string())?;
        assert_eq!(ceiling(), None);
        fs::write(root.join("a/memory.current"), "0")?;
        assert_eq!(ceiling(), Some(4096));
        fs::write(root.join("a/memory.current"), (14_u64 << 30).to_string())?;
        assert_eq!(ceiling(), Some(1024));
        assert_eq!(linux_ceiling(info, "1:memory:/\n0::/", root), None);
        Ok(())
    }

    #[test]
    fn only_diagnostic_channels_and_known_signatures_count() {
        let msg = "JavaScript heap out of memory";
        assert!(notification(&json!({"method":"window/logMessage","params":{"type":3,"message":"Registered OutOfMemoryError handler"}})).is_none());
        let guard = Budget::choose(1, None, Some(10));
        assert!(exhausted_budget(&guard.check(12, "LSP").unwrap_err()));
        assert!(exhausted_budget(&guard.oom("heap out of memory", 5)));
        assert!(notification(&json!({"error":{"message":msg}})).is_some());
        assert!(notification(
            &json!({"method":"textDocument/publishDiagnostics","params":{"message":msg}})
        )
        .is_none());
        assert!(notification(
            &json!({"method":"window/logMessage","params":{"message":"heap usage 10%"}})
        )
        .is_none());
        let mut bytes = vec![b'x'; 4090];
        bytes.extend_from_slice(msg.as_bytes());
        assert_eq!(
            stderr(std::io::Cursor::new(bytes)).recv().unwrap(),
            "heap out of memory"
        );
    }
}
