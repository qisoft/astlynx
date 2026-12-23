//! Collect representative paths during the same bounded walk used by effects.
//! Memoized effects alone cannot distinguish a leaf from an unreachable symbol.
use crate::*;

#[derive(Default)]
pub(crate) struct Trace {
    target: String,
    /// The definition to start at, if a name would not be enough.
    pub start: Option<Value>,
    source: Option<Value>,
    chain: Option<Vec<Value>>,
    callees: Vec<Value>,
}

impl Trace {
    pub fn visit(&mut self, definition: &Value, chain: &mut [Value]) {
        let location = json!({
            "name": definition["name"], "path": definition["path"],
            "line": definition["line"], "column": definition["column"]
        });
        if let Some(step) = chain.last_mut() {
            step["definition"] = location;
            step["evidence"] = json!("inferred");
        } else {
            self.source = Some(location);
        }
        if chain.len() == 1 {
            self.callees.push(chain[0].clone());
        }
        if definition["name"] == self.target && self.chain.is_none() {
            self.chain = Some(chain.to_vec());
        }
    }
}

fn boundary(event: &Value) -> bool {
    event["evidence"] == "unknown" || event["kind"] == "cycle"
}

impl graph::Graph<'_> {
    pub(crate) fn trace(
        &self,
        q: &Value,
        file: Option<String>,
        start: Option<&Value>,
        limit: usize,
    ) -> Result<Value> {
        let explain = q["op"] == "explain";
        let target = strv(q, "target");
        let effect = strv(q, "to_effect");
        match (explain, q.get("target"), q.get("to_effect")) {
            (true, None, None) => {}
            (false, Some(_), None) if !target.is_empty() => {}
            (false, None, Some(_)) if !effect.is_empty() => {}
            _ => bail!("path expects exactly one target or to_effect, explain accepts neither"),
        }
        ensure!(
            q.get("file").is_none() || file.is_some(),
            "source file required"
        );
        let name = strv(q, "name");
        let mut trace = Trace {
            target: target.to_owned(),
            start: start.cloned(),
            ..Trace::default()
        };
        let mut report = self.effects(name, None, file, false, Some(&mut trace))?;
        let events = report["effects"].as_array().context("missing effects")?;
        let incomplete = events.iter().any(boundary)
            || report["truncated"] == true
            || report["libraries"]
                .as_array()
                .is_some_and(|nodes| nodes.iter().any(|n| n["partial_extraction"] == true));
        let mut result = json!({
            "name": name, "source": trace.source,
            "incomplete": incomplete, "truncated": report["truncated"],
            "scope": "Syntax only. Bindings and execution are unverified. Missing paths do not prove absence."
        });
        if explain {
            result["status"] = json!(if trace.source.is_some() {
                "explained"
            } else {
                "unresolved"
            });
            result["output_limited"] = json!(trace.callees.len() > limit || events.len() > limit);
            trace.callees.truncate(limit);
            result["callees"] = json!(trace.callees);
            result["effects"] = json!(&events[..events.len().min(limit)]);
            for key in ["properties", "possible_conflicts"] {
                result[key] = report[key].take();
            }
            return Ok(result);
        }
        if !effect.is_empty() {
            result["to_effect"] = json!(effect);
            if let Some(event) = events.iter().find(|e| e["kind"] == effect && !boundary(e)) {
                result["effect"] = json!({
                    "kind": effect, "site": event.get("site").or_else(|| event["chain"].as_array()?.last()),
                    "evidence": event["evidence"], "reason": event["reason"]
                });
                trace.chain = event["chain"].as_array().cloned();
            }
        } else {
            result["target"] = json!(target);
        }
        let found = trace.chain.is_some();
        result["status"] = json!(if found { "found" } else { "no_known_path" });
        result["evidence"] = json!(if found { "inferred" } else { "unknown" });
        result["chain"] = json!(trace.chain);
        let mut boundaries: Vec<_> = events.iter().filter(|e| boundary(e)).collect();
        result["output_limited"] = json!(boundaries.len() > limit);
        boundaries.truncate(limit);
        result["boundaries"] = json!(boundaries);
        Ok(result)
    }
}
