//! Check the daemon reply before CLI or MCP exposes a token or claims success.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Component, Path};

pub(super) fn checked(home: &Path, q: &Value, mut response: Value) -> Result<Value> {
    ensure!(response.get("error").is_none(), "invalid daemon error");
    let reply = response.get_mut("ok").context("missing daemon result")?;
    ensure!(reply.get("error").is_none(), "contradictory daemon result");
    // The daemon canonicalizes MCP roots, including /tmp on macOS.
    let root = Path::new(q["root"].as_str().context("missing root")?).canonicalize()?;
    if q["op"] == "edit" {
        ensure!(
            q["hybrid"] == true
                && reply["hybrid"] == true
                && reply["outcome"] == "approval_required"
                && reply["edits"] == q["edits"]
                && reply.get("result").is_none()
                && reply.get("changed").is_none()
                && reply.get("verification").is_none()
                && reply.get("unavailable").is_none()
                && reply.get("truncated").is_none_or(|v| v == false)
                && reply.get("incomplete").is_none_or(|v| v == false)
                && valid_report(&root, reply, false)
                && astlynx::validate_preview(home, &root, reply).is_ok(),
            "Hybrid edit preview does not match the saved plan. Preview again."
        );
        return Ok(reply.take());
    }
    if q["op"] == "apply" {
        let verification = &reply["verification"];
        ensure!(
            reply.get("outcome").is_none_or(|v| v == "verified")
                && q["token"].as_str().is_some_and(|token| {
                    verification["plan_id"] == blake3::hash(token.as_bytes()).to_hex().as_str()
                })
                && verification["matches_plan"] == true
                && verification["failed"].as_array().is_some_and(Vec::is_empty)
                && reply.get("unavailable").is_none()
                && reply.get("token").is_none()
                && valid_report(&root, reply, true),
            "Post-write verification failed or incomplete. Files may have changed. Inspect the diff before retrying. {}",
            if q["format"] == "agent" {
                crate::output::rename::render(reply)
            } else {
                reply.to_string()
            }
        );
        reply["outcome"] = json!("verified");
    } else if reply["unavailable"].is_array()
        && reply.get("token").is_none()
        && reply.get("result").is_none()
        && reply.get("verification").is_none()
        && reply.get("changed").is_none()
    {
        reply["outcome"] = json!("unavailable");
    } else {
        ensure!(
            reply.get("outcome").is_none_or(|v| v == "approval_required")
                && reply.get("truncated").is_none_or(|value| value == false)
                && reply.get("incomplete").is_none_or(|value| value == false)
                && reply.get("changed").is_none()
                && reply.get("verification").is_none()
                && reply.get("unavailable").is_none()
                && reply["summary"]["new_name"] == q["new_name"]
                && reply.get("result").is_some()
                && reply.get("edits").is_none()
                && reply.get("hybrid") == q.get("hybrid")
                && astlynx::validate_preview(home, &root, reply).is_ok()
                && valid_report(&root, reply, false)
                && confirms_definition(&root, q, reply),
            "Incomplete rename preview or wrong definition. Restart Astlynx after upgrading and preview again."
        );
        // Only the client has matched the reply to the saved plan and current
        // bytes. A positional lookup does not select an indexed definition.
        let by_definition = q.get("name").is_some() || q.get("handle").is_some();
        if !by_definition {
            reply["position"] = json!({"path":q["file"],"line":q["line"],"column":q["column"]});
        }
        reply["review"]["checks"] = json!({
            "saved_plan":true,
            "file_hashes":reply["summary"]["files"].as_array().unwrap().len(),
            "edit_positions":reply["summary"]["edits"],
            "definition_in_edits":by_definition.then_some(true)
        });
        reply["outcome"] = json!("approval_required");
    }
    Ok(reply.take())
}

// Both lists are produced in the same path order from the validated documents.
fn valid_report(root: &Path, reply: &Value, applying: bool) -> bool {
    let summary = &reply["summary"];
    let Some(files) = summary["files"].as_array() else {
        return false;
    };
    if !["old_name", "new_name"]
        .iter()
        .all(|key| summary[key].as_str().is_some_and(|s| !s.is_empty()))
        || summary["old_name"] == summary["new_name"]
    {
        return false;
    }
    let mut total = 0u64;
    let mut previous = None;
    for (i, file) in files.iter().enumerate() {
        let (Some(path), Some(edits)) = (file["path"].as_str(), file["edits"].as_u64()) else {
            return false;
        };
        let relative = Path::new(path);
        if edits == 0
            || previous.is_some_and(|p| p >= relative)
            || path.is_empty()
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return false;
        }
        previous = Some(relative);
        let Some(sum) = total.checked_add(edits) else {
            return false;
        };
        total = sum;
        if applying {
            if reply["changed"][i] != json!(root.join(path)) {
                return false;
            }
        } else if !reply["review"]["locations"][path]
            .as_array()
            .is_some_and(|sites| sites.len() as u64 == edits && sites.iter().all(Value::is_string))
        {
            return false;
        }
    }
    total > 0
        && (applying
            || reply["review"]["locations"]
                .as_object()
                .is_some_and(|m| m.len() == files.len()))
        && summary["edits"] == total
        && (!applying
            || reply["changed"]
                .as_array()
                .is_some_and(|c| c.len() == files.len()))
}

// Older daemons could ignore the symbol and use positional defaults at 1:1.
fn confirms_definition(root: &Path, q: &Value, reply: &Value) -> bool {
    if q.get("name").is_none() && q.get("handle").is_none() {
        return reply.get("definition").is_none();
    }
    let site = &reply["definition"];
    let Some(path) = site["path"].as_str() else {
        return false;
    };
    if let Some(file) = q["file"].as_str() {
        if root.join(file).canonicalize().ok().as_deref() != Some(&root.join(path)) {
            return false;
        }
    }
    (q.get("handle").is_some() || reply["summary"]["old_name"] == q["name"])
        && site["line"].as_u64().is_some_and(|n| n > 0)
        && site["column"].as_u64().is_some_and(|n| n > 0)
        && reply["review"]["locations"][path]
            .as_array()
            .is_some_and(|sites| {
                sites.contains(&json!(format!("{}:{}", site["line"], site["column"])))
            })
}
