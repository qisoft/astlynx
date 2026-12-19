//! One opt-in approval slot per canonical checkout. Ordinary plans remain independent.
use super::*;

pub(super) fn slot(home: &Path, root: &Path) -> PathBuf {
    home.join(format!(
        "hybrid-{}",
        hash(root.as_os_str().as_encoded_bytes())
    ))
}

// Preview releases its SQLite transaction while the provider runs. Keep the
// slot locked across that gap, including replacement, refusal and apply.
pub(super) fn lock(path: &Path) -> Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    fs2::FileExt::try_lock_exclusive(&file).context("hybrid rename in progress")?;
    Ok(file)
}

pub(crate) fn begin(home: &Path, root: &Path, q: &Value) -> Result<fs::File> {
    let path = slot(home, root);
    let guard = lock(&path)?;
    let target = match strv(q, "op") {
        "rename" => {
            ensure!(
                q["name"].is_string() && q["new_name"].is_string(),
                "start a hybrid rename by symbol"
            );
            json!([q["name"], q["new_name"]])
        }
        "edit" | "decline" => {
            let previous: Value = serde_json::from_slice(
                &fs::read(&path).context("start with a hybrid rename preview")?,
            )?;
            previous["hybrid"].clone()
        }
        _ => bail!("hybrid requires rename, edit or decline"),
    };
    // Revoke first, even if lookup, LSP or explicit-site validation fails.
    // A pending slot has no generation or documents and cannot be applied.
    let mut pending = tempfile::NamedTempFile::new_in(home)?;
    serde_json::to_writer(&mut pending, &json!({"hybrid":target}))?;
    pending.persist(&path)?;
    if q["op"] == "edit" {
        ensure!(
            target == json!([q["edits"][0]["old"], q["edits"][0]["new"]]),
            "hybrid edits must keep the original rename target"
        );
    }
    Ok(guard)
}
