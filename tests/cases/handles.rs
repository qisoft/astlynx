use super::*;

fn rejected(s: &Sandbox, op: &str, args: &[&str], reason: &str) {
    let output = s.cmd().arg(op).arg(&s.root).args(args).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains(reason),
        "{op} {args:?}: {error}"
    );
}

#[test]
fn reuse_a_selected_declaration_without_guessing() {
    let s = Sandbox::new();
    s.write("a.ts", "function run() {}\nfunction a() { run() }");
    s.write("b.ts", "function run() {}\nfunction b() { run() }");
    let plain = s.get("definitions", "run");
    let mut saved = s.query_with(&s.root, "definitions", "run", &["--save-result"]);
    let id = saved.as_object_mut().unwrap().remove("handle").unwrap();
    assert_eq!(saved, plain);
    let id = id.as_str().unwrap();
    let text = report(&s, "symbols", &["run", "--save-result"]);
    assert!(
        text.contains("Result: R") && text.contains("#2 b.ts"),
        "{text}"
    );
    for budget in ["128", "256", "1024"] {
        let page = report(
            &s,
            "symbols",
            &["run", "--save-result", "--max-tokens", budget, "--json"],
        );
        assert!(page.len() <= budget.parse::<usize>().unwrap());
        assert!(
            serde_json::from_str::<Value>(&page).unwrap()["handle"].is_string(),
            "{page}"
        );
    }
    let agent = report(
        &s,
        "definitions",
        &["run", "--save-result", "--format", "agent"],
    );
    assert!(
        agent.contains("Result: R") && agent.contains("#2 "),
        "{agent}"
    );
    let one = report(
        &s,
        "expand",
        &[
            id,
            "2",
            "--format",
            "agent",
            "--context",
            "auto",
            "--max-tokens",
            "1024",
        ],
    );
    assert!(
        one.contains("#2 ") && one.contains("b.ts") && one.contains("function run"),
        "{one}"
    );
    let expanded = s.query_with(&s.root, "expand", id, &["2"]);
    assert_eq!(expanded["items"][0]["path"], "b.ts");
    assert_eq!(expanded["items"][0]["rank"], 2);
    let limited = s.query_with(&s.root, "expand", id, &["2", "--max-tokens", "1024"]);
    assert_eq!(limited["items"][0]["rank"], 2);
    for args in [vec![id, "2"], vec![id, "2", "--max-tokens", "1024"]] {
        assert!(report(&s, "expand", &args).contains("#2 b.ts"));
    }
    assert_eq!(
        expanded["items"][0]["context"]["lines"][1],
        "function b() { run() }"
    );
    let impact: Value = serde_json::from_str(&report(
        &s,
        "impact",
        &["--handle", id, "--item", "2", "--json"],
    ))
    .unwrap();
    assert_eq!(
        impact,
        s.query_with(&s.root, "impact", "run", &["--from", "b.ts"])
    );
    assert_eq!(impact["items"][0]["path"], "b.ts");
    let checked = report(
        &s,
        "impact",
        &[
            "--handle",
            id,
            "--item",
            "2",
            "--cross-check",
            "--context",
            "auto",
            "--format",
            "agent",
            "--max-tokens",
            "1024",
        ],
    );
    assert!(
        checked.len() <= 1024
            && checked.contains("Cross-check")
            && checked.contains("[exact]")
            && checked.contains("b.ts")
            && checked.contains("function b()"),
        "{checked}"
    );
    rejected(&s, "impact", &["--handle", id], "ambiguous");
    rejected(&s, "rename", &["--handle", id, "newRun"], "ambiguous");
    rejected(&s, "expand", &[id, "3"], "outside");
    rejected(&s, "expand", &[id, "0"], "1..500");
    rejected(&s, "expand", &[id, "1", "--watch"], "watch");
    rejected(
        &s,
        "impact",
        &["--handle", id, "--from", "a.ts"],
        "another target",
    );
    rejected(&s, "apply", &[id], "invalid token");
    rejected(&s, "apply", &["--handle", id, id], "handle requires");
    let first = s.query_with(
        &s.root,
        "symbols",
        "run",
        &["--save-result", "--limit", "1"],
    );
    rejected(
        &s,
        "expand",
        &[first["handle"].as_str().unwrap()],
        "ambiguous",
    );
    s.write("c.ts", "class A { run() {} } class B { run() {} }");
    let same = s.query_with(
        &s.root,
        "definitions",
        "run",
        &["--save-result", "--from", "c.ts", "--limit", "1"],
    );
    rejected(
        &s,
        "impact",
        &["--handle", same["handle"].as_str().unwrap(), "--item", "1"],
        "ambiguous impact",
    );
}

#[test]
fn handles_require_the_same_daemon_root_and_generation() {
    let s = Sandbox::new();
    s.write("a.ts", "function run() {}");
    let save = || s.query_with(&s.root, "definitions", "run", &["--save-result"]);
    let saved = save();
    let id = saved["handle"].as_str().unwrap();
    let other = s.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(s.root.join("a.ts"), other.join("a.ts")).unwrap();
    for root in [&other, Path::new(".")] {
        assert!(!s
            .cmd()
            .current_dir(&s.root)
            .arg("expand")
            .arg(root)
            .arg(id)
            .output()
            .unwrap()
            .status
            .success());
    }
    assert!(report(&s, "expand", &[id]).contains("1 | function run()"));
    for lock in ["bun.lock", "bun.lockb", "package-lock.json"] {
        s.write(lock, "old");
        let page = save();
        s.write(lock, "new");
        rejected(&s, "expand", &[page["handle"].as_str().unwrap()], "stale");
    }
    s.write("new.ts", "run()");
    rejected(&s, "expand", &[id], "stale");
    rejected(&s, "impact", &["--handle", id], "stale");
    rejected(&s, "rename", &["--handle", id, "changed"], "stale");
    let next = save();
    s.write("a.ts", "function run() { }");
    rejected(&s, "expand", &[next["handle"].as_str().unwrap()], "stale");
    let next = save();
    report(&s, "clean", &[]);
    rejected(&s, "expand", &[next["handle"].as_str().unwrap()], "expired");
    let next = save();
    s.stop();
    rejected(&s, "expand", &[next["handle"].as_str().unwrap()], "expired");
    assert!(s
        .query_with(&s.root, "definitions", "missing", &["--save-result"])
        .get("handle")
        .is_none());
}

#[test]
fn mcp_and_cli_share_handles_and_reject_mixed_targets() {
    let s = Sandbox::new();
    s.write("a.ts", "function run() {}\nrun()");
    let id = s.query_with(&s.root, "symbols", "run", &["--save-result"])["handle"].take();
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"id":1,"method":"tools/list"})).unwrap();
    for q in [
        json!({"root":s.root,"op":"definitions","name":"run","save_result":true}),
        json!({"root":s.root,"op":"expand","handle":id,"context":0,"format":"text"}),
        json!({"root":s.root,"op":"impact","handle":id,"cross_check":true}),
        json!({"root":s.root,"op":"impact","handle":id,"name":"run"}),
        json!({"root":s.root,"op":"impact","handle":id,"target":"other"}),
        json!({"root":s.root,"op":"expand","handle":id,"to_effect":"db.write"}),
        json!({"root":s.root,"op":"rename","handle":id,"file":"a.ts","new_name":"changed"}),
        json!({"root":s.root,"op":"apply","handle":id,"token":"a".repeat(64)}),
        json!({"root":s.root,"op":"expand","handle":id,"item":null}),
        json!({"root":".","op":"expand","handle":id}),
        json!({"root":s.root,"op":"definitions","name":"run","save_result":true,"watch":true}),
    ] {
        writeln!(
            input,
            "{}",
            json!({"id":2,"method":"tools/call","params":{"name":"astlynx","arguments":q}})
        )
        .unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].take())
        .collect();
    let fields = &replies[0]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(fields["save_result"]["type"], "boolean");
    assert_eq!(fields["item"]["minimum"], 1);
    assert!(fields["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("expand")));
    assert_eq!(replies.len(), 12);
    for (i, r) in replies.iter().enumerate().skip(1) {
        assert_eq!(r["isError"], i > 3, "{r}");
    }
    let payload = |i: usize| {
        serde_json::from_str::<Value>(replies[i]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert!(report(&s, "expand", &[payload(1)["handle"].as_str().unwrap()]).contains("run()"));
    let text = replies[2]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("1 | function run()") && !text.contains("2 |"),
        "{text}"
    );
    assert_eq!(payload(3)["items"][0]["line"], 2);
    assert_eq!(payload(3)["cross_check"]["exact"], 1);
}
