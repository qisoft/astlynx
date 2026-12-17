use super::*;

fn fixture() -> Sandbox {
    let s = Sandbox::new();
    let mut source = format!(
        "function run(){{db.write();{}}}\n",
        "plugin.act();".repeat(300)
    );
    for n in 0..55 {
        source.push_str(&format!("function owner{n}(){{run()}}\n"));
    }
    s.write("🌲-é.ts", &source);
    fs::write(s.root.join("skipped.ts"), [255]).unwrap();
    s
}

const OPS: [&str; 4] = ["callers", "references", "impact", "effects"];

#[test]
fn cli_preserves_rows_ranks_and_uncertainty() {
    let s = fixture();
    for op in OPS {
        let out = report(&s, op, &["run", "--max-tokens", "1536", "--json"]);
        assert!(out.len() <= 1536);
        let page: Value = serde_json::from_str(&out).unwrap();
        let summary = &page["summary"];
        assert_eq!(summary["truncated_by"], "max_tokens", "{out}");
        assert_eq!(summary["skipped"], 1);
        assert_eq!(page["truncated"], true);
        let key = if op == "effects" { "effects" } else { "items" };
        let shown = page[key].as_array().unwrap();
        assert!(!shown.is_empty());
        assert_eq!(
            summary["omitted"],
            summary["total"].as_u64().unwrap() as usize - shown.len()
        );
        assert!(out.contains("🌲-é.ts"));
        if op == "effects" {
            assert!(summary["unknown_omitted"].as_u64().unwrap() > 0);
            assert_eq!(shown[0]["kind"], "db.write");
            assert!(page["scope"].as_str().unwrap().contains("Syntax only"));
        } else {
            assert_eq!(page["evidence"], "inferred");
        }
        let expanded = s.query_with(
            &s.root,
            op,
            "run",
            &["--max-tokens", "4096", "--expand", "3"],
        );
        assert_eq!(expanded[key].as_array().unwrap().len(), 1);
        assert_eq!(expanded[key][0]["rank"], 3);
        if op == "effects" {
            assert!(expanded[key][0]["chain"].is_array());
        } else {
            let original = s.get(op, "run");
            let mut selected = expanded[key][0].clone();
            selected.as_object_mut().unwrap().remove("rank");
            assert_eq!(selected, original[key][2]);
        }
        let text = report(
            &s,
            op,
            &[
                "run",
                "--max-tokens",
                "2048",
                "--budget",
                "1024",
                "--limit",
                "40",
            ],
        );
        assert!(
            text.len() <= 1024 && text.contains("Truncated by budget"),
            "{text}"
        );
        assert!(text.contains("#1") && text.contains("skipped"));
    }
}

#[test]
fn tiny_limits_and_oversized_contracts_do_not_hide_incompleteness() {
    let s = fixture();
    s.write(
        ".astlynx.json",
        &json!({"contracts":{"run":{"purity":true,"invariants":["🌲".repeat(1000)]}}}).to_string(),
    );
    for op in OPS {
        for limit in [128, 256, 512, 1024] {
            let bound = limit.to_string();
            let out = report(&s, op, &["run", "--max-tokens", &bound, "--json"]);
            assert!(out.len() <= limit, "{out}");
            let v: Value = serde_json::from_str(&out).unwrap();
            assert!(
                v["truncated_by"] == "max_tokens" || v["summary"]["truncated_by"] == "max_tokens"
            );
            if op == "effects" {
                assert!(out.contains("unknown") && out.contains("skipped"), "{out}");
                if limit >= 256 {
                    assert!(out.contains("purity"), "{out}");
                }
            }
            let text = report(&s, op, &["run", "--max-tokens", &bound]);
            assert!(text.len() <= limit && text.contains("max_tokens"), "{text}");
        }
    }
    for n in ["0", "127", "1048577", "-1", "1.5"] {
        let out = s
            .cmd()
            .arg("effects")
            .arg(&s.root)
            .args(["run", "--max-tokens", n])
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
    }
}

#[test]
fn mcp_checks_bounds_formats_and_protects_controls() {
    use std::io::{BufRead, BufReader};
    let s = fixture();
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut request = |method: &str, args: Value| {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":method,"params":{"name":"astlynx","arguments":args}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    };
    let schema = request("tools/list", json!({}));
    assert_eq!(
        schema["tools"][0]["inputSchema"]["properties"]["max_tokens"]["minimum"],
        128
    );
    for op in OPS {
        for format in ["text", "json"] {
            let args = json!({"root":s.root,"op":op,"name":"run","format":format,"max_tokens":1024,"limit":40});
            let result = request("tools/call", args);
            assert_eq!(result["isError"], false);
            let body = result["content"][0]["text"].as_str().unwrap();
            assert!(body.len() < 1024 && body.contains("max_tokens"), "{body}");
            if format == "json" {
                let v: Value = serde_json::from_str(body).unwrap();
                assert_eq!(v["summary"]["budget_truncated"], true);
            } else {
                assert!(body.contains("Truncated by max_tokens"));
            }
        }
    }
    for (op, bound) in [
        ("rename", json!(512)),
        ("apply", json!(512)),
        ("callers", Value::Null),
        ("effects", json!(true)),
        ("impact", json!(4)),
    ] {
        let result = request(
            "tools/call",
            json!({"root":s.root,"op":op,"name":"run","max_tokens":bound}),
        );
        assert_eq!(result["isError"], true);
        if matches!(op, "rename" | "apply") {
            assert!(result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("max_tokens"));
        }
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn budget_distinguishes_display_from_graph_limits_and_keeps_warnings() {
    let s = Sandbox::new();
    s.write("app.ts", "function run(){}\nfunction useIt(){ run() }");
    fs::write(s.root.join("skipped.ts"), [255]).unwrap();
    let text = report(&s, "callers", &["run", "--max-tokens", "4096"]);
    assert!(text.contains("skipped.ts"), "{text}");
    let page = s.query_with(&s.root, "callers", "run", &["--max-tokens", "320"]);
    assert_eq!(page["truncated"], false, "{page}");
    assert_eq!(page["summary"]["truncated_by"], "max_tokens", "{page}");
    assert_eq!(page["summary"]["skipped"], 1);
}

#[test]
fn bounded_context_keeps_numbered_lines_and_can_expand_one_call() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        "function run() {}\nfunction first(){ run() }\nfunction second(){ run() }\n",
    );
    let flags = [
        "--context",
        "0",
        "--max-tokens",
        "2048",
        "--budget",
        "1024",
        "--expand",
        "2",
    ];
    let result = s.query_with(&s.root, "callers", "run", &flags);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["rank"], 2);
    assert_eq!(result["items"][0]["context"]["start_line"], 3);
    let args = [&["run"][..], &flags].concat();
    let text = report(&s, "callers", &args);
    assert!(text.contains("3 | function second(){ run() }"), "{text}");
    assert!(!text.contains("function first"));
    assert!(text.len() <= 1024);
    s.write(
        "app.ts",
        &format!(
            "function run() {{}}\nfunction first(){{ run() }} // {}",
            "🐈".repeat(500)
        ),
    );
    let compact = s.query_with(
        &s.root,
        "callers",
        "run",
        &["--context", "0", "--max-tokens", "1024"],
    );
    assert_eq!(compact["summary"]["context_omitted"], true, "{compact}");
    assert_eq!(compact["items"][0]["path"], "app.ts");
    assert_eq!(compact["summary"]["truncated_by"], "max_tokens");
}
