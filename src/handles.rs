//! Short-lived, daemon-local declaration pages shared by CLI and MCP clients.
use crate::{context, strv};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_PAGES: usize = 64;
const MAX_PAGE_BYTES: usize = 128 * 1024;
const TTL: Duration = Duration::from_secs(600);

pub const HELP: &str = "astlynx symbols ABS_ROOT [NAME] --save-result
astlynx definitions ABS_ROOT NAME --save-result
astlynx expand ABS_ROOT HANDLE [N] [--context 0..10]
astlynx impact ABS_ROOT --handle HANDLE [--item N]
astlynx rename ABS_ROOT --handle HANDLE [--item N] NEW_NAME (preview only)";

pub fn extend_schema(fields: &mut Value) {
    fields["save_result"] = json!({"type":"boolean","description":"Save an inspect, symbols or definitions page in the daemon for up to 10 minutes. Returns handle on nonempty pages."});
    fields["handle"] = json!({"type":"string","pattern":"^R[0-9a-f]{16}$","description":"Use a saved declaration with expand, inspect, impact or rename preview in the same absolute root. Omit name, owner, file, line and column."});
    fields["item"] = json!({"type":"integer","minimum":1,"maximum":500,"description":"1-based saved declaration. Required for multiple or truncated results."});
}

pub fn validate(q: &Value) -> Result<()> {
    let op = strv(q, "op");
    if let Some(save) = q.get("save_result") {
        ensure!(save.is_boolean(), "save_result must be boolean");
        if save == true {
            ensure!(
                matches!(op, "symbols" | "definitions" | "inspect"),
                "save_result requires symbols, definitions or inspect"
            );
            ensure!(q["watch"] != true, "cannot save a watched result");
        }
    }
    if let Some(id) = q.get("compare") {
        ensure!(op == "inspect", "compare requires inspect");
        ensure!(q["watch"] != true, "cannot compare a watched result");
        well_formed(id)?;
    } else if q.get("handle").is_none() {
        ensure!(
            op != "expand" && q.get("item").is_none(),
            "result handle required"
        );
    }
    if q.get("handle").is_none() {
        return item(q);
    }
    ensure!(
        matches!(op, "expand" | "impact" | "rename" | "inspect"),
        "handle requires expand, inspect, impact or rename preview"
    );
    ensure!(
        q["watch"] != true
            && q["changed"] != true
            && [
                "name",
                "owner",
                "file",
                "line",
                "column",
                "token",
                "target",
                "to_effect"
            ]
            .iter()
            .all(|key| q.get(key).is_none()),
        "handle cannot be combined with watch, changed, token or another target"
    );
    well_formed(&q["handle"])?;
    item(q)?;
    ensure!(
        op != "rename" || !strv(q, "new_name").is_empty(),
        "new_name required"
    );
    Ok(())
}

fn well_formed(id: &Value) -> Result<()> {
    let id = id.as_str().unwrap_or("");
    ensure!(
        id.len() == 17
            && id.starts_with('R')
            && id[1..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid result handle"
    );
    Ok(())
}

fn item(q: &Value) -> Result<()> {
    ensure!(
        q.get("item")
            .is_none_or(|item| item.as_u64().is_some_and(|n| (1..=500).contains(&n))),
        "item must be 1..500"
    );
    Ok(())
}

struct Page {
    id: String,
    root: String,
    generation: String,
    created: Instant,
    truncated: bool,
    // Encoded rows bound retained memory even for unusually long names or paths.
    rows: Box<[u8]>,
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Page>>);

impl Cache {
    fn pages(&self) -> std::sync::MutexGuard<'_, VecDeque<Page>> {
        let mut pages = self.0.lock().unwrap();
        pages.retain(|p| p.created.elapsed() < TTL);
        pages
    }

    pub fn clean(&self, root: &str) {
        self.pages().retain(|p| p.root != root);
    }

    pub fn save(
        &self,
        c: &Connection,
        root: &str,
        status: &Value,
        result: &mut Value,
    ) -> Result<()> {
        let items = result["items"].as_array().context("missing declarations")?;
        if items.is_empty() {
            return Ok(());
        }
        let rows = serde_json::to_vec(items)?;
        ensure!(
            rows.len() <= MAX_PAGE_BYTES,
            "result too large to save; lower --limit"
        );
        let id: String = c.query_row("SELECT 'R'||lower(hex(randomblob(8)))", [], |row| {
            row.get(0)
        })?;
        let mut pages = self.pages();
        ensure!(
            !pages.iter().any(|page| page.id == id),
            "handle collision; retry search"
        );
        if pages.len() == MAX_PAGES {
            pages.pop_front();
        }
        pages.push_back(Page {
            id: id.clone(),
            root: root.into(),
            generation: status["generation"]
                .as_str()
                .context("missing generation")?
                .into(),
            created: Instant::now(),
            // For a card the flag is about the analysis, not the declaration.
            truncated: result["truncated"] == true && result["status"] != "resolved",
            rows: rows.into_boxed_slice(),
        });
        result["handle"] = json!(id);
        Ok(())
    }

    pub fn select(&self, root: &str, q: &Value) -> Result<(String, Value)> {
        let pages = self.pages();
        let page = pages
            .iter()
            .find(|p| p.id == *q.get("handle").unwrap_or(&q["compare"]) && p.root == root)
            .context("unknown or expired result handle for this root; repeat search")?;
        let mut items: Vec<Value> = serde_json::from_slice(&page.rows)?;
        ensure!(
            q.get("item").is_some() || (items.len() == 1 && !page.truncated),
            "ambiguous result; specify a 1-based item"
        );
        let rank = q["item"].as_u64().unwrap_or(1) as usize;
        ensure!(rank <= items.len(), "item outside saved result");
        Ok((page.generation.clone(), items.swap_remove(rank - 1)))
    }
}

pub(crate) fn resolve(c: &Connection, root: &str, q: &Value, row: &Value) -> Result<Value> {
    let path = strv(row, "path");
    let name = strv(row, "name");
    ensure!(
        !name.is_empty() && name.chars().count() < crate::parser::NAME_LIMIT,
        "empty or potentially truncated declaration name"
    );
    let mut resolved = q.clone();
    resolved["file"] = json!(path);
    resolved["name"] = json!(name);
    if q["op"] == "inspect" {
        // The generation is unchanged, so the exact position still holds.
        resolved["line"] = row["line"].clone();
        resolved["column"] = row["column"].clone();
    } else if q["op"] == "impact" {
        // Graph impact is scoped by path and name, not declaration position.
        let count: usize = c.query_row(
            "SELECT count(*) FROM files f JOIN blobs b ON b.id=f.blob JOIN facts t ON t.blob=b.seq
             WHERE f.root=? AND f.path=? AND t.kind='definitions' AND t.name=?",
            [root, path, name],
            |r| r.get(0),
        )?;
        ensure!(
            count == 1,
            "ambiguous {}: multiple declarations in selected file",
            strv(q, "op")
        );
    } else if q["op"] == "rename" {
        let blob: String = c.query_row(
            "SELECT blob FROM files WHERE root=? AND path=?",
            [root, path],
            |r| r.get(0),
        )?;
        let mut remaining = u64::MAX;
        let text = context::read(Path::new(root), path, &blob, &mut remaining)
            .map_err(anyhow::Error::msg)?;
        let line = row["line"].as_u64().context("missing declaration line")? as usize;
        let col = row["column"]
            .as_u64()
            .context("missing declaration column")? as usize;
        let source = text
            .split('\n')
            .nth(line.saturating_sub(1))
            .context("missing declaration line")?;
        let prefix = source
            .get(..col.saturating_sub(1))
            .context("invalid declaration column")?;
        ensure!(
            line > 0 && col > 0 && source[prefix.len()..].starts_with(name),
            "declaration does not match source"
        );
        resolved["line"] = json!(line);
        resolved["column"] = json!(prefix.encode_utf16().count() + 1);
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_fifo_and_expiry_without_sleeping() {
        let c = Connection::open_in_memory().unwrap();
        let cache = Cache::default();
        let status = json!({"generation":"a"});
        let mut page = json!({"items":[{"name":"test"}]});
        cache.save(&c, "/repo", &status, &mut page).unwrap();
        let first = page["handle"].clone();
        for _ in 0..MAX_PAGES {
            cache.save(&c, "/repo", &status, &mut page).unwrap();
        }
        let select = |id: &Value| cache.select("/repo", &json!({"handle":id}));
        assert_eq!(cache.pages().len(), MAX_PAGES);
        assert!(select(&first).is_err());
        assert_eq!(select(&page["handle"]).unwrap().1["name"], "test");
        cache.pages().back_mut().unwrap().created -= TTL;
        assert!(select(&page["handle"]).is_err());
        let mut large = json!({"items":[{"path":"x".repeat(MAX_PAGE_BYTES)}]});
        assert!(cache.save(&c, "/repo", &status, &mut large).is_err());
        assert_eq!(cache.pages().len(), MAX_PAGES - 1);
    }
}
