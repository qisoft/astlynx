use super::*;

const CHECK: &[&str] = &["--cross-check"];

#[test]
fn same_line_receivers_aliases_and_transitive_edges() {
    let s = Sandbox::new();
    s.write("a.ts", "export function save(){}\nfunction middle(){save(); save()} function outer(){middle()}\n// saveMore $save _save ésave save$ save_ save1 saveé save()");
    s.write(
        "b.ts",
        "import {save as invoke} from './a'; function go(){invoke()}",
    );
    s.write("c.ts", "function run(){ '🌲'; obj\n  .save(); obj.save() }");
    let agent = report(
        &s,
        "impact",
        &[
            "save",
            "--cross-check",
            "--depth",
            "2",
            "--format",
            "agent",
            "--context",
            "auto",
            "--max-tokens",
            "2048",
        ],
    );
    assert!(
        agent.contains("Cross-check")
            && agent.contains("completeness unknown")
            && agent.contains("[exact]")
            && agent.contains("depth=2 parent="),
        "{agent}"
    );
    let plain = s.get("impact", "save");
    assert!(plain.get("cross_check").is_none());
    let v = s.query_with(&s.root, "impact", "save", CHECK);
    let c = &v["cross_check"];
    assert_eq!(v["evidence"], "inferred");
    assert_eq!(
        v["items"].as_array().unwrap().len(),
        plain["items"].as_array().unwrap().len()
    );
    assert_eq!(c["exact"], 4, "{v}");
    assert_eq!(c["ambiguous"], 2);
    assert_eq!(c["other_symbol"], 1);
    assert_eq!(c["unmatched"], 1);
    assert_eq!(c["possible_misses"], 2, "{v}");
    assert_eq!(v["possible_misses"][0]["line"], 3);
    assert_eq!(v["possible_misses"][0]["call_hint"], true);
    assert_eq!(c["lsp"], "not_requested");
    assert_eq!(c["completeness"], "unknown");
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r.get("verification").is_none()));
}

#[test]
fn missing_uses_and_incomplete_coverage_are_advisory() {
    let s = Sandbox::new();
    s.write("a.ts", "function save(){}\nfunction f(){save(); save()}");
    s.write(
        "deep.ts",
        &format!("{}save(){}", "(".repeat(260), ")".repeat(260)),
    );
    fs::write(s.root.join("invalid.ts"), [255]).unwrap();
    let outside = s.dir.path().join("outside.ts");
    fs::write(&outside, "// save").unwrap();
    std::os::unix::fs::symlink(outside, s.root.join("link.ts")).unwrap();
    let v = s.query_with(
        &s.root,
        "callers",
        "save",
        &["--cross-check", "--limit", "1", "--context", "0"],
    );
    let c = &v["cross_check"];
    assert_eq!(v["skipped"], json!(["invalid.ts"]));
    assert_eq!(v["items"][0]["context"]["start_line"], 2);
    assert_eq!(v["incomplete"], true);
    assert_eq!(v["summary"]["partial"], 1);
    assert_eq!(v["partial_extraction"][0]["path"], "deep.ts");
    assert_eq!(c["files_scanned"], 2);
    assert_eq!(c["possible_misses"], 2);
    assert_eq!(c["samples_omitted"], 1);
    for reason in ["graph_truncated", "skipped_files", "partial_extraction"] {
        assert!(
            c["warnings"].as_array().unwrap().contains(&json!(reason)),
            "{v}"
        );
    }
    let full = s.query_with(&s.root, "callers", "save", CHECK);
    assert_eq!(full["possible_misses"][0]["path"], "deep.ts");
}

#[test]
fn scan_and_render_limits_keep_warnings() {
    let s = Sandbox::new();
    s.write("a.ts", &format!("// {}\nobj.save()", "save ".repeat(4100)));
    let v = s.query_with(&s.root, "callers", "save", CHECK);
    let c = &v["cross_check"];
    assert_eq!(c["text_hits"], 4096);
    assert_eq!(c["unchecked"], 1);
    assert_eq!(c["unmatched"], 0);
    assert_eq!(c["warnings"], json!(["scan_limit"]));
    assert_eq!(v["possible_misses"].as_array().unwrap().len(), 12);
    for flag in ["--budget", "--max-tokens"] {
        let json = report(
            &s,
            "callers",
            &["save", "--cross-check", flag, "1024", "--json"],
        );
        assert!(json.len() <= 1024);
        let page: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(page["summary"]["budget_truncated"], true);
        assert_eq!(page["cross_check"]["warnings"], c["warnings"]);
        let text = report(&s, "callers", &["save", "--cross-check", flag, "1024"]);
        assert!(
            text.len() <= 1024
                && text.contains("scan_limit")
                && text.contains("completeness unknown")
        );
    }
    let tiny = s.query_with(
        &s.root,
        "callers",
        "save",
        &["--cross-check", "--max-tokens", "128"],
    );
    assert_eq!(tiny["cross_check_omitted"], true);
    for bound in ["128", "320", "400"] {
        let text = report(
            &s,
            "callers",
            &["save", "--cross-check", "--max-tokens", bound],
        );
        assert!(
            !text.starts_with('{') && text.contains("max_tokens"),
            "{text}"
        );
    }
}

#[test]
fn mcp_schema_validation_text_and_opt_in_lsp() {
    use std::io::{BufRead, BufReader};
    let s = Sandbox::new();
    s.write("a.ts", "function save(){}");
    s.write("b.ts", "function save(){}");
    s.write("c.ts", "function run(){save();save()}");
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut request = |method: &str, extra: Value| {
        let mut args = json!({"root":s.root,"op":"references","name":"save","cross_check":true});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":method,"params":{"name":"astlynx","arguments":args}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].take()
    };
    let schema = request("tools/list", json!({}));
    assert_eq!(
        schema["tools"][0]["inputSchema"]["properties"]["cross_check"]["type"],
        "boolean"
    );
    assert_eq!(
        schema["tools"][0]["inputSchema"]["properties"]["reuse_lsp"]["type"],
        "boolean"
    );
    let text = request("tools/call", json!({"format":"text"}));
    assert!(text["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("2 ambiguous"));
    for op in ["references", "callers", "impact"] {
        let response = request(
            "tools/call",
            json!({"op":op,"verify_lsp":true,"provider":"no-such-provider"}),
        );
        let v: Value =
            serde_json::from_str(response["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(v["cross_check"]["lsp"], "unavailable", "{v}");
        assert_eq!(v["cross_check"]["ambiguous"], 2);
        assert!(v["items"][0]["verification"]["unavailable"].is_array());
        assert!(v["items"][1].get("verification").is_none());
    }
    for bad in [
        json!({"op":"effects"}),
        json!({"op":"impact","changed":true}),
        json!({"cross_check":"true"}),
        json!({"name":"*"}),
        json!({"provider":"python3"}),
        json!({"verify_lsp":1}),
        json!({"reuse_lsp":true}),
    ] {
        assert_eq!(request("tools/call", bad)["isError"], true);
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn only_explicit_verification_requests_one_definition_and_preserves_inference() {
    let s = Sandbox::new();
    s.write("a.ts", "function save(){}");
    s.write("b.ts", "function save(){}");
    s.write("c.ts", "'🌲'; save(); save()");
    s.get("index", "");
    let log = s.dir.path().join("requests");
    let server = r#"
import json, sys
stream = sys.stdin.buffer
while True:
    for header in stream:
        if header.startswith(b'Content-Length:'):
            length = int(header.split(b':')[1])
        if not header.strip():
            break
    else:
        break
    msg = json.loads(stream.read(length))
    if 'id' not in msg:
        continue
    if msg['method'] == 'initialize':
        result = {'capabilities': {'definitionProvider': True}}
    else:
        assert msg['method'] == 'textDocument/definition'
        with open(sys.argv[1], 'a') as f:
            print(json.dumps(msg['params']['position']), file=f)
        result = {'uri':'file:///unrelated.ts', 'range':{'start':{'line':0,'character':0},'end':{'line':0,'character':4}}}
    data = json.dumps({'jsonrpc':'2.0', 'id':msg['id'], 'result':result})
    print('Content-Length: %d\r\n\r\n%s' % (len(data), data), end='', flush=True)
"#;
    fs::write(
        s.dir.path().join("state/providers.json"),
        json!([{"language":"typescript","command":"python3","args":["-c",server,log]}]).to_string(),
    )
    .unwrap();
    let v = s.query_with(&s.root, "references", "save", CHECK);
    assert_eq!(v["cross_check"]["lsp"], "not_requested");
    assert!(!log.exists());
    let verify = || {
        s.query_with(
            &s.root,
            "references",
            "save",
            &[
                "--cross-check",
                "--verify-lsp",
                "--reuse-lsp",
                "--provider",
                "python3",
            ],
        )
    };
    let v = verify();
    assert_eq!(v["cross_check"]["lsp"], "response", "{v}");
    assert_eq!(
        v["items"][0]["verification"]["result"]["uri"],
        "file:///unrelated.ts"
    );
    assert_eq!(v["cross_check"]["ambiguous"], 2);
    assert_eq!(v["evidence"], "inferred");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(log).unwrap()).unwrap(),
        json!({"line":0,"character":6})
    );
    assert_eq!(v["items"][0]["verification"]["lsp_reused"], false);
    assert_eq!(verify()["items"][0]["verification"]["lsp_reused"], true);
}

#[test]
fn graph_page_files_take_priority_over_the_scan_limit() {
    let s = Sandbox::new();
    for i in 0..512 {
        s.write(&format!("f{i}.ts"), "// empty");
    }
    s.write("z.ts", "function save(){} save()");
    let v = s.query_with(
        &s.root,
        "callers",
        "save",
        &[
            "--cross-check",
            "--verify-lsp",
            "--provider",
            "no-such-provider",
        ],
    );
    assert_eq!(v["cross_check"]["files_scanned"], 512);
    assert_eq!(v["cross_check"]["exact"], 1);
    assert_eq!(v["cross_check"]["warnings"], json!(["scan_limit"]));
    assert_eq!(v["cross_check"]["lsp"], "no_eligible_site");
}

#[test]
fn truncated_receiver_or_scan_does_not_corroborate_a_method() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        &format!(
            "function run() {{ client('{}')\n.a()\n.b()\n.c()\n.save(); }}",
            "x".repeat(340)
        ),
    );
    let v = s.query_with(&s.root, "callers", "save", CHECK);
    assert_eq!(v["items"][0]["text_match"], "unchecked", "{v}");
    s.write(
        "app.ts",
        &format!(
            "// {}\nfunction run() {{ save.save(); }}",
            "save ".repeat(4095)
        ),
    );
    let v = s.query_with(&s.root, "callers", "save", CHECK);
    assert_eq!(v["items"][0]["text_match"], "unchecked", "{v}");
    assert_eq!(v["cross_check"]["exact"], 0);
}
