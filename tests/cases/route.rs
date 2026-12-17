use super::*;

fn route(s: &Sandbox, name: &str, task: &str, limit: &str) -> Value {
    s.query_with(&s.root, "route", name, &["--task", task, "--limit", limit])
}

#[test]
fn route_lexical_is_bounded_and_skips_indexing() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "const other = rareWidgetSuffix; _rareWidget(); $rareWidget();\n'🦀'; rareWidget();",
    );
    s.write("z.ts", "function rareWidget() {}");
    s.write(".gitignore", "ignored.ts\n");
    s.write("ignored.ts", "function rareWidget() {}");
    let outside = s.dir.path().join("outside.ts");
    fs::write(&outside, "function rareWidget() {}").unwrap();
    std::os::unix::fs::symlink(outside, s.root.join("link.ts")).unwrap();

    let result = route(&s, "rareWidget", "references", "10");
    assert_eq!(result["strategy"], "lexical");
    assert_eq!(result["evidence"], "inferred");
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    assert_eq!(result["items"][0]["line"], 2);
    assert_eq!(result["items"][0]["column"], 9);
    assert_eq!(
        route(&s, "rareWidget", "references", "1")["items"][0]["path"],
        "a.ts"
    );
    assert_eq!(result["truncated"], false);
    assert_eq!(result["ambiguity"], "unknown");
    let first = route(&s, "rareWidget", "locate", "1");
    assert_eq!(first["items"][0]["path"], "z.ts");
    assert_eq!(first["truncated"], true);
    assert_eq!(first["scan_incomplete"], false);
    assert_eq!(route(&s, "unknownName", "locate", "1")["items"], json!([]));
    s.write("large.ts", &" ".repeat((2 << 20) + 1));
    let partial = route(&s, "rareWidget", "locate", "10");
    assert_eq!(partial["scan_incomplete"], true);
    assert_eq!(partial["truncated"], true);
    assert!(!s.dir.path().join("state/ledger-v1.sqlite").exists());
}

#[test]
fn route_collisions_survive_small_limits_and_lsp_is_explicit() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function rareWidget() { x.rareWidget(); y.rareWidget() }",
    );
    s.write("b.ts", "function rareWidget() {}");
    let located = route(&s, "rareWidget", "locate", "1");
    assert_eq!(located["strategy"], "graph");
    assert_eq!(located["items"].as_array().unwrap().len(), 1);
    assert_eq!(located["ambiguity"], "multiple definitions");
    assert_eq!(located["truncated"], true);
    let refs = route(&s, "rareWidget", "references", "10");
    assert_eq!(refs["definitions"].as_array().unwrap().len(), 2);
    assert_eq!(refs["items"].as_array().unwrap().len(), 2);
    assert_eq!(refs["calls"]["items"][0]["match"], "name");
    assert!(refs["calls"]["items"][0].get("verification").is_none());
    let verified = s.query_with(
        &s.root,
        "route",
        "rareWidget",
        &[
            "--task",
            "references",
            "--verify-lsp",
            "--reuse-lsp",
            "--provider",
            "no-such-provider",
        ],
    );
    let calls = &verified["calls"]["items"];
    assert!(calls[0]["verification"]["unavailable"].is_array());
    assert!(calls[1].get("verification").is_none());
    s.write("b.ts", "class Widget { rareWidget() {} }");
    let mixed = route(&s, "rareWidget", "locate", "10");
    assert_eq!(mixed["ambiguity"], "multiple definitions");
    s.write("b.ts", "function other() {}");
    s.write("a.ts", "rareWidget(); rareWidget();");
    let unresolved = route(&s, "rareWidget", "locate", "10");
    assert_eq!(unresolved["ambiguity"], "unresolved");
    assert_eq!(unresolved["item_kind"], "reference");
    assert_eq!(unresolved["items"].as_array().unwrap().len(), 2);
    s.write(
        "a.ts",
        &format!("function rareWidget() {{}} {}", "rareWidget();".repeat(8)),
    );
    let noisy = route(&s, "rareWidget", "references", "2");
    assert_eq!(noisy["strategy"], "graph");
    assert_eq!(noisy["ambiguity"], "one indexed definition");
    assert_eq!(noisy["truncated"], true);
}

#[test]
fn route_structural_tasks_use_graph_without_edits() {
    let s = Sandbox::new();
    let source = "function inner() {} function middle() { inner() } function outer() { middle() }";
    s.write("a.ts", source);
    let impact = route(&s, "inner", "impact", "10");
    assert_eq!(impact["strategy"], "graph");
    assert_eq!(impact["items"][1]["name"], "middle");
    let rename = route(&s, "inner", "rename", "10");
    assert_eq!(rename["strategy"], "graph");
    assert_eq!(rename["definitions"][0]["column"], 10);
    assert_eq!(rename["items"][0]["name"], "inner");
    assert!(rename.get("token").is_none());
    assert!(rename.get("edits").is_none());
    for flags in [
        vec![],
        vec!["--task", "other"],
        vec!["--task", "rename", "--task", "locate"],
        vec!["--task", "rename", "replacement"],
        vec!["--task", "locate", "--limit", "0"],
        vec!["--task", "rename", "--limit", "501"],
        vec!["--task", "impact", "--provider", "server"],
    ] {
        let o = s
            .cmd()
            .arg("route")
            .arg(&s.root)
            .arg("inner")
            .args(flags)
            .output()
            .unwrap();
        assert!(!o.status.success());
    }
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), source);
}

#[test]
fn route_cli_and_mcp_share_text_json_and_validation() {
    let s = Sandbox::new();
    s.write("x.py", "def buildInvoice(): pass");
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":0,"method":"tools/list"})
    )
    .unwrap();
    for (id, extra) in [
        json!({"format":"json"}),
        json!({"format":"text"}),
        json!({"task":"rename","new_name":"bad"}),
        json!({"name":"*"}),
        json!({"task":null}),
    ]
    .iter()
    .enumerate()
    {
        let mut args = json!({"root":s.root,"op":"route","name":"buildInvoice","task":"locate"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id+1,"method":"tools/call","params":{"name":"astlynx","arguments":args}})).unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].take())
        .collect();
    assert_eq!(replies.len(), 6);
    let fields = &replies[0]["tools"][0]["inputSchema"]["properties"];
    assert!(fields["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("route")));
    assert_eq!(
        fields["task"]["enum"],
        json!(["locate", "references", "impact", "rename"])
    );
    let msg = |i: usize| replies[i]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(msg(1)).unwrap(),
        s.query_with(&s.root, "route", "buildInvoice", &["--task", "locate"])
    );
    let cli = s
        .cmd()
        .arg("route")
        .arg(&s.root)
        .args(["buildInvoice", "--task", "locate"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(cli.stdout).unwrap(),
        format!("{}\n", msg(2))
    );
    assert!(msg(2).contains("x.py:1:5"));
    for r in &replies[3..] {
        assert_eq!(r["isError"], true);
    }
}

#[test]
fn route_generic_method_is_a_second_declaration() {
    let s = Sandbox::new();
    s.write(
        "store.ts",
        "function save() {} class Store { save<T>(value: T) {} }",
    );
    let result = route(&s, "save", "locate", "1");
    assert_eq!(result["strategy"], "graph");
    assert_eq!(result["ambiguity"], "multiple definitions");
    assert_eq!(result["truncated"], true);
}

#[test]
fn route_discloses_bounded_partial_extraction() {
    let s = Sandbox::new();
    let nested = format!("{}target(){}", "(".repeat(260), ")".repeat(260));
    s.write("deep.ts", &nested);
    s.write("other.ts", &nested);
    let result = route(&s, "target", "rename", "1");
    assert_eq!(result["partial_extraction"][0]["path"], "deep.ts");
    assert_eq!(result["partial_extraction"].as_array().unwrap().len(), 1);
    assert_eq!(result["coverage_truncated"], true);
    assert_eq!(result["incomplete"], true);
    assert!(astlynx::route::render(&result).contains("deep.ts"));
}
