use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use include_dir::{include_dir, Dir};
use std::{
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    process::Command,
};

static DEFAULTS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/languages");
const LIMIT: u64 = 32 * 1024 * 1024;

fn bundled(id: &str) -> Result<Files> {
    let dir = DEFAULTS.get_dir(id).context("not a bundled language")?;
    let mut files = Files::new();
    for file in dir.files().chain(dir.dirs().flat_map(|d| d.files())) {
        files.insert(
            file.path().strip_prefix(id)?.to_str().unwrap().into(),
            file.contents().to_vec(),
        );
    }
    Ok(files)
}
pub(super) fn installed(home: &Path, suffix: &str) -> Result<BTreeMap<String, PathBuf>> {
    let mut paths = BTreeMap::new();
    let dir = home.join("languages");
    if dir.try_exists()? {
        for f in fs::read_dir(dir)? {
            let f = f?;
            let name = f.file_name();
            if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(suffix)) {
                ensure!(
                    valid(id) && f.file_type()?.is_file(),
                    "invalid language file"
                );
                paths.insert(id.to_owned(), f.path());
            }
        }
    }
    Ok(paths)
}
pub(super) fn stamp(home: &Path, native: &[parser::Module]) -> Result<String> {
    let mut out = String::new();
    for suffix in [".pack", ".model"] {
        for (id, p) in installed(home, suffix)? {
            let m = p.metadata()?;
            out += &format!("{id}{suffix}:{}:{}:{};", m.ino(), m.ctime(), m.ctime_nsec());
        }
    }
    for m in native {
        out += &format!("{}:{:?};", m.id, m.extensions)
    }
    Ok(out)
}
pub(super) fn load(home: &Path, change: Option<Package>) -> Result<Modules> {
    let paths = installed(home, ".pack")?;
    let mut ids: BTreeSet<_> = DEFAULTS
        .dirs()
        .map(|d| d.path().to_str().unwrap().to_owned())
        .chain(paths.keys().cloned())
        .collect();
    let mut modules = vec![];
    if let Some(p) = change {
        ids.remove(&p.meta.id);
        p.expand(&mut modules)?
    }
    for id in ids {
        let files = if let Some(path) = paths.get(&id) {
            ensure!(
                path.metadata()?.len() < LIMIT * 2,
                "oversized language pack"
            );
            let data = fs::read(path)?;
            if data.is_empty() {
                continue;
            }
            let encoded: BTreeMap<String, String> = serde_json::from_slice(&data)?;
            encoded
                .into_iter()
                .map(|(k, v)| Ok((k, STANDARD.decode(v)?)))
                .collect::<Result<_>>()?
        } else {
            bundled(&id)?
        };
        let p = Package::read(files).with_context(|| format!("loading {id}"))?;
        ensure!(p.meta.id == id, "package identity mismatch");
        p.expand(&mut modules)?;
    }
    Ok(modules)
}

fn allowed(name: &str) -> bool {
    matches!(
        name,
        "model.toml"
            | "language.toml"
            | "syntax.toml"
            | "effects.toml"
            | "providers.toml"
            | "LICENSE"
    ) || (!name.contains('/') && name.ends_with(".wasm"))
        || (name.starts_with("queries/")
            && name.ends_with(".scm")
            && name.matches('/').count() == 1)
}
fn directory(dir: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut total = 0;
    for folder in [dir.to_owned(), dir.join("queries")] {
        if !folder.try_exists()? {
            continue;
        }
        ensure!(
            folder.symlink_metadata()?.is_dir(),
            "expected real directory"
        );
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let key = path
                .strip_prefix(dir)?
                .to_str()
                .context("non-UTF8 resource")?;
            if !allowed(key) {
                continue;
            }
            total += entry.metadata()?.len();
            ensure!(
                entry.file_type()?.is_file() && total <= LIMIT && files.len() < 128,
                "invalid package resource {key}"
            );
            files.insert(key.to_owned(), fs::read(path)?);
        }
    }
    Ok(files)
}
fn archive(path: &Path) -> Result<Files> {
    let file = fs::File::open(path)?;
    ensure!(file.metadata()?.len() <= LIMIT, "archive too large");
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(file)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "expanded archive too large");
    let mut tar = tar::Archive::new(bytes.as_slice());
    let mut prefix = None;
    let mut files = Files::new();
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some((folder, key)) = path.to_str().and_then(|p| p.split_once('/')) else {
            continue;
        };
        if !allowed(key) {
            continue;
        }
        ensure!(
            !folder.is_empty()
                && folder != ".."
                && folder != "."
                && prefix.get_or_insert_with(|| folder.to_owned()) == folder,
            "expected one package folder"
        );
        ensure!(
            entry.header().entry_type().is_file() && entry.size() <= LIMIT && files.len() < 128,
            "invalid archive member"
        );
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        ensure!(
            files.insert(key.to_owned(), bytes).is_none(),
            "duplicate package resource"
        );
    }
    Ok(files)
}
pub(super) fn fetch(spec: &str) -> Result<Files> {
    let tmp = tempfile::tempdir()?;
    if let Some(name) = spec.strip_prefix("npm:") {
        let (pkg, version) = name
            .rsplit_once('@')
            .filter(|(p, _)| !p.is_empty())
            .unwrap_or((name, "latest"));
        let valid_part = |s: &str| {
            !s.is_empty()
                && !s.starts_with(['.', '-'])
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
        };
        ensure!(
            valid_part(version)
                && (valid_part(pkg)
                    || pkg
                        .strip_prefix('@')
                        .and_then(|s| s.split_once('/'))
                        .is_some_and(|(scope, p)| valid_part(scope) && valid_part(p))),
            "expected npm:package or npm:@scope/package@version"
        );
        let status = Command::new("npm")
            .current_dir(tmp.path())
            .args([
                "pack",
                "--ignore-scripts",
                "--silent",
                "--",
                &format!("{pkg}@{version}"),
            ])
            .stdout(std::process::Stdio::null())
            .status()?;
        ensure!(status.success(), "npm pack failed");
        let path = fs::read_dir(tmp.path())?
            .filter_map(Result::ok)
            .map(|p| p.path())
            .find(|p| p.extension().is_some_and(|e| e == "tgz"))
            .context("npm archive missing")?;
        archive(&path)
    } else if let Some(spec) = spec.strip_prefix("crate:") {
        let (name, version) = spec
            .split_once('@')
            .context("expected crate:name@version")?;
        ensure!(
            valid(name)
                && !version.is_empty()
                && version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)),
            "invalid crate specifier"
        );
        let path = tmp.path().join("package.crate");
        let status = Command::new("curl")
            .args([
                "-q",
                "--proto",
                "=https",
                "-fsSL",
                "--max-filesize",
                "33554432",
                "--max-time",
                "120",
                "-A",
                "astlynx (github.com/qisoft/astlynx)",
                "-o",
            ])
            .arg(&path)
            .arg(format!(
                "https://crates.io/api/v1/crates/{name}/{version}/download"
            ))
            .status()?;
        ensure!(status.success(), "crate download failed");
        archive(&path)
    } else if Path::new(spec).is_dir() {
        directory(Path::new(spec))
    } else if Path::new(spec).is_file() {
        archive(Path::new(spec))
    } else {
        bail!("use a directory, archive, npm:package or crate:name@version")
    }
}

pub(super) fn lock(home: &Path, exclusive: bool) -> Result<fs::File> {
    let dir = home.join("languages");
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    if exclusive {
        fs2::FileExt::lock_exclusive(&lock)?;
    } else {
        fs2::FileExt::lock_shared(&lock)?;
    }
    Ok(lock)
}
pub fn manage(home: &Path, action: &str, spec: &str) -> Result<Value> {
    let dir = home.join("languages");
    let fetched = matches!(action, "install" | "check")
        .then(|| fetch(spec))
        .transpose()?;
    if let Some(files) = &fetched {
        if files.contains_key("model.toml") {
            return models::manage_files(home, action, files);
        }
    }
    let _lock = lock(home, action != "list" && action != "check")?;
    if action == "list" {
        let paths = installed(home, ".pack")?;
        let rows: Vec<_> = load(home, None)?
            .iter()
            .map(|m| {
                let meta = &m.package.meta;
                let source = if paths.contains_key(&meta.id) {
                    "installed"
                } else {
                    "bundled"
                };
                json!({
                    "id": meta.id, "language": m.id, "version": meta.version,
                    "extensions": m.extensions, "parser": m.parses(), "source": source,
                    "digest": m.package.key, "upstream": meta.upstream,
                })
            })
            .collect();
        return Ok(json!({"languages":rows}));
    }
    if action == "remove" {
        ensure!(valid(spec), "invalid language id");
        let path = dir.join(format!("{spec}.pack"));
        ensure!(
            path.exists() || DEFAULTS.get_dir(spec).is_some(),
            "unknown language"
        );
        if DEFAULTS.get_dir(spec).is_some() {
            tempfile::NamedTempFile::new_in(&dir)?.persist(path)?;
        } else {
            fs::remove_file(path)?;
        }
        return Ok(json!({"removed":spec}));
    }
    ensure!(
        matches!(action, "install" | "restore" | "check"),
        "use install, check, list, remove or restore"
    );
    let files = if action == "restore" {
        ensure!(valid(spec), "invalid id");
        bundled(spec)?
    } else {
        fetched.context("missing package")?
    };
    let encoded: BTreeMap<_, _> = files
        .iter()
        .map(|(k, v)| (k.clone(), STANDARD.encode(v)))
        .collect();
    let package = Package::read(files)?;
    let id = package.meta.id.clone();
    let version = package.meta.version.clone();
    let digest = package.key.clone();
    let modules = load(home, Some(package))?;
    for m in modules
        .iter()
        .filter(|m| m.package.meta.id == id && m.parses())
    {
        m.runtime()?;
    }
    let path = dir.join(format!("{id}.pack"));
    if action == "restore" {
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    } else if action == "install" {
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut tmp, &encoded)?;
        tmp.flush()?;
        tmp.persist(path)?;
    }
    Ok(json!({"action":action,"id":id,"version":version,"digest":digest}))
}
