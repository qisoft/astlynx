//! One transaction and one graph for a bounded list of parser queries.
use crate::*;
use std::time::Instant;

pub const MAX_QUERIES: usize = 32;
pub const MAX_INPUT: usize = 128 * 1024;
pub const READS: &[&str] = &[
    "symbols",
    "definitions",
    "references",
    "types",
    "implementations",
    "imports",
    "callers",
    "callees",
    "impact",
    "diagnostics",
    "effects",
    "purity",
    "determinism",
    "idempotence",
    "transactions",
    "invariants",
];

pub(crate) fn validate(q: &Value) -> Result<()> {
    let queries = q["queries"].as_array().context("queries array required")?;
    ensure!(
        (1..=MAX_QUERIES).contains(&queries.len()),
        "expected 1 to {MAX_QUERIES} queries"
    );
    ensure!(
        serde_json::to_vec(queries)?.len() <= MAX_INPUT,
        "batch exceeds 128 KiB"
    );
    ensure!(
        queries.iter().filter(|q| q["op"] == "inspect").count() <= inspect::MAX_BATCH,
        "expected at most {} inspect queries",
        inspect::MAX_BATCH
    );
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Query<'a> {
    op: &'a str,
    #[serde(default)]
    name: &'a str,
    #[serde(default)]
    file: &'a str,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    40
}

fn read(graph: &graph::Graph, value: &Value) -> Result<Value> {
    use serde::Deserialize;
    ensure!(value.is_object(), "query object required");
    if value["op"] == "inspect" {
        inspect::validate(value)?;
        ensure!(
            [
                "root",
                "handle",
                "item",
                "compare",
                "save_result",
                "watch",
                "verify_lsp"
            ]
            .iter()
            .all(|k| value.get(k).is_none()),
            "a batched inspect accepts name, owner, file, line, column, intent, select and limit"
        );
        let limit = value["limit"].as_u64().unwrap_or(12) as usize;
        return graph.query(value, limit);
    }
    let Query {
        op,
        name,
        file,
        limit,
    } = Query::deserialize(value)?;
    ensure!(READS.contains(&op), "expected a read-only parser operation");
    ensure!((1..=500).contains(&limit), "limit must be 1 to 500");
    graph.query(&json!({"op":op,"name":name,"file":file}), limit)
}

pub(crate) fn run(
    graph: &graph::Graph,
    q: &Value,
    status: &Value,
    refresh_us: u128,
) -> Result<Value> {
    let mut remaining = 8 * 1024 * 1024;
    let mut results = Vec::new();
    for (index, query) in q["queries"].as_array().unwrap().iter().enumerate() {
        let start = Instant::now();
        let mut item = json!({"index":index, "op":strv(query,"op")});
        let result = read(graph, query);
        let elapsed = start.elapsed();
        let sql = graph.row_time.take();
        item["timings_us"] =
            json!({"row_sql":sql.as_micros(),"resolution":elapsed.saturating_sub(sql).as_micros()});
        match result {
            Ok(value) => {
                let size = serde_json::to_vec(&value)?.len();
                if size > remaining {
                    item["error"] = json!("batch result budget exceeded (8 MiB)");
                } else {
                    remaining -= size;
                    item["result"] = value;
                }
            }
            // Never swallow a transaction failure or suppress Ledger's busy retry.
            Err(e) if e.is::<rusqlite::Error>() => return Err(e),
            Err(e) => item["error"] = json!(format!("{e:#}")),
        }
        results.push(item);
    }
    Ok(
        json!({"generation":status["generation"],"refresh":status["refresh"],
        "timings_us":{"refresh":refresh_us,"scan":status["scan_us"]},"results":results}),
    )
}
