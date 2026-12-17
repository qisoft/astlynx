use super::*;

#[test]
fn grouped_rows_use_original_ranks_and_escape_source() {
    let s = Sandbox::new();
    s.write(
        "z.ts",
        "function save() {}\nfunction a() { save(); save() }",
    );
    s.write("a\n\x1b[31m.ts", "function b() { obj.save() }");
    let plain = s.get("callers", "save");
    let out = report(&s, "callers", &["save", "--format", "agent"]);
    assert!(
        out.contains("inferred") && out.contains("[name]") && out.contains("[local]"),
        "{out}"
    );
    assert!(
        out.contains(r#"a\n\u{1b}[31m.ts"#) && !out.contains('\x1b'),
        "{out}"
    );
    assert_eq!(out.matches("z.ts").count(), 1);
    assert!(out.find("#3 ").unwrap() < out.find("#1 ").unwrap());
    for (i, row) in plain["items"].as_array().unwrap().iter().enumerate() {
        let rank = (i + 1).to_string();
        let marker = format!("#{} {}:{}", rank, row["line"], row["column"]);
        assert!(out.contains(&marker));
        let one = report(
            &s,
            "callers",
            &["save", "--format", "agent", "--expand", &rank],
        );
        assert!(one.contains(&marker) && one.contains("2 omitted"), "{one}");
        assert_eq!(one.contains("target "), row.get("target").is_some());
    }
    assert_eq!(plain, s.get("callers", "save"));
    let excerpt = report(
        &s,
        "references",
        &["save", "--format", "agent", "--context", "0"],
    );
    assert!(excerpt.contains("2 | \"function a()"));
    let empty = report(&s, "definitions", &["missing", "--format", "agent"]);
    assert!(empty.contains("0/0") && empty.contains("no binding guarantee"));
}

#[test]
fn agent_limits_coverage_and_route_verification() {
    let s = Sandbox::new();
    s.write(
        "calls.ts",
        &format!("function run() {{ {} }}", "obj.save();".repeat(75)),
    );
    s.write("types.ts", "export type * from './model'");
    s.write(
        "view.tsx",
        "const Box = styled.div<{size:number}>``; const view = <p>One & two</p>",
    );
    fs::write(s.root.join("skipped.ts"), [255]).unwrap();
    let route = [
        "save",
        "--task",
        "rename",
        "--format",
        "agent",
        "--verify-lsp",
        "--provider",
        "no-such-provider",
    ];
    let result = report(&s, "route", &route);
    for marker in [
        "graph",
        "unresolved",
        "reference",
        "caller [name]",
        "unavailable",
        "incomplete",
        "partial",
        "skipped 1",
        "truncated",
    ] {
        assert!(result.contains(marker), "{marker}: {result}");
    }
    let one = report(&s, "route", &[&route[..], &["--expand", "1"]].concat());
    assert!(
        one.contains("verification_omitted") && !one.contains("unavailable"),
        "{one}"
    );
    for (flags, bound, cause) in [
        (vec!["--budget", "1024"], 1024, "budget"),
        (
            vec!["--budget", "1024", "--max-tokens", "2048"],
            1024,
            "budget",
        ),
        (vec!["--max-tokens", "128"], 128, "max_tokens"),
    ] {
        let out = report(&s, "route", &[&route[..], &flags].concat());
        assert!(
            out.len() <= bound && out.contains(&format!("Truncated by {cause}")),
            "{out}"
        );
        if bound == 1024 {
            assert!(
                out.contains("omitted")
                    && out.contains("partial")
                    && out.contains("skipped")
                    && out.contains("verification_omitted"),
                "{out}"
            );
        }
    }
    let diag = report(&s, "diagnostics", &["--format", "agent"]);
    assert!(
        diag.contains("partial") && diag.contains("skipped 1") && !diag.contains("skipped.ts"),
        "{diag}"
    );
    let out = report(
        &s,
        "references",
        &[
            "save",
            "--format",
            "agent",
            "--context",
            "0",
            "--max-tokens",
            "512",
        ],
    );
    assert!(
        out.len() <= 512 && out.contains("context omitted") && out.contains("#1 "),
        "{out}"
    );
}

fn add_coverage_gaps(s: &Sandbox) {
    let deep = format!("{}other(){}", "(".repeat(260), ")".repeat(260));
    for i in 0..30 {
        s.write(&format!("unrelated-{i:02}.ts"), &deep);
    }
    for i in 0..2 {
        fs::write(s.root.join(format!("skipped-{i}.ts")), [255]).unwrap();
    }
}

#[test]
fn rename_coverage_summary_keeps_source_under_budget() {
    let s = Sandbox::new();
    add_coverage_gaps(&s);
    let mut bytes = 0;
    for i in 0..8 {
        s.write(
            &format!("orders{i}.ts"),
            &format!("export function save{i}() {{}}\nfunction use{i}() {{ save{i}() }}"),
        );
    }
    for i in 0..8 {
        let name = format!("save{i}");
        let args = [name.as_str(), "--task", "rename", "--format", "agent"];
        let full = report(&s, "find", &args);
        bytes += full.len();
        for bound in ["--budget", "--max-tokens"] {
            let bounded = report(&s, "find", &[&args[..], &[bound, "1024"]].concat());
            assert_eq!(bounded, full);
        }
        for marker in [
            "2/2",
            "#1 1:17",
            "#2 2:19",
            "function use",
            "Discovery only.",
            "incomplete",
            "partial 30",
            "skipped 2",
        ] {
            assert!(full.contains(marker), "{full}");
        }
        assert!(
            !full.contains("unrelated-") && !full.contains("skipped-"),
            "{full}"
        );
    }
    eprintln!("8 rename queries with 30 gaps and 2 skipped files: {bytes} bytes");

    let args = ["save0", "--task", "rename", "--limit", "3"];
    let agent = report(
        &s,
        "find",
        &[&args[..], &["--format", "agent", "--expand", "2"]].concat(),
    );
    assert!(
        agent.contains("partial 3")
            && agent.contains("coverage_truncated")
            && agent.contains("1 omitted")
            && !agent.contains("unrelated-"),
        "{agent}"
    );
    let text = report(&s, "find", &args);
    assert!(
        text.contains("3 gaps")
            && text.contains("coverage_truncated")
            && !text.contains("... truncated"),
        "{text}"
    );
}

#[test]
fn mcp_matches_cli_and_rejects_unsupported_views() {
    use std::io::{BufRead, BufReader};
    let s = Sandbox::new();
    s.write("x.ts", "function save() {}\nfunction use() { save() }");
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
        serde_json::from_str::<Value>(&line).unwrap()["result"].take()
    };
    let schema = request("tools/list", json!({}));
    assert!(
        schema["tools"][0]["inputSchema"]["properties"]["format"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("agent"))
    );
    let mut check_agent = |op: &str, args: Value, flags: &[&str]| {
        let reply = request("tools/call", args);
        assert_eq!(reply["isError"], false, "{reply}");
        let body = reply["content"][0]["text"].as_str().unwrap();
        assert_eq!(report(&s, op, flags), format!("{body}\n"));
        body.to_owned()
    };
    for op in [
        "route",
        "find",
        "definitions",
        "references",
        "callers",
        "callees",
        "impact",
        "symbols",
        "imports",
        "types",
        "implementations",
        "diagnostics",
    ] {
        let mut args =
            json!({"op":op,"root":s.root,"name":"save","format":"agent","max_tokens":512});
        let mut flags = vec!["save", "--format", "agent", "--max-tokens", "512"];
        if matches!(op, "route" | "find") {
            args["task"] = json!("locate");
            flags.extend(["--task", "locate"]);
        }
        let body = check_agent(op, args, &flags);
        assert!(body.len() < 512 && body.contains("inferred"));
        if op == "route" {
            assert!(
                body.contains("lexical")
                    && body.contains("unknown")
                    && body.contains("declaration?")
            );
        }
    }
    add_coverage_gaps(&s);
    let args = json!({"op":"find","root":s.root,"name":"save","task":"rename"});
    let mut agent_args = args.clone();
    agent_args["format"] = json!("agent");
    agent_args["max_tokens"] = json!(1024);
    let flags = [
        "save",
        "--task",
        "rename",
        "--format",
        "agent",
        "--max-tokens",
        "1024",
    ];
    let body = check_agent("find", agent_args.clone(), &flags);
    assert!(
        body.contains("partial 30")
            && !body.contains("unrelated-")
            && !body.contains("Selected file"),
        "{body}"
    );
    for (file, warning) in [
        ("./skipped-0.ts", "Selected file was skipped."),
        ("unrelated-00.ts", "Selected file has partial extraction."),
    ] {
        agent_args["file"] = json!(file);
        let scoped = check_agent(
            "find",
            agent_args.clone(),
            &[&flags[..], &["--from", file]].concat(),
        );
        assert!(scoped.contains(warning) && scoped.len() <= 1024, "{scoped}");
    }
    let details = request("tools/call", args);
    let page: Value =
        serde_json::from_str(details["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        page,
        s.query_with(&s.root, "find", "save", &["--task", "rename"])
    );
    assert_eq!(page["partial_extraction"].as_array().unwrap().len(), 30);
    assert_eq!(page["partial_extraction"][0]["path"], "unrelated-00.ts");
    assert_eq!(page["skipped"].as_array().unwrap().len(), 2);
    for op in ["apply", "rename", "batch", "effects"] {
        let mut args = json!({"op":op,"root":s.root,"format":"agent"});
        if matches!(op, "rename" | "apply") {
            args["budget"] = json!(1024);
        }
        let result = request("tools/call", args);
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("format agent"));
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    for flags in [
        vec!["--json"],
        vec!["--expand", "501"],
        vec!["--max-tokens", "127"],
        vec!["--changed"],
        vec!["--summary"],
        vec!["--format", "agent"],
    ] {
        let output = s
            .cmd()
            .arg("impact")
            .arg(&s.root)
            .args(["save", "--format", "agent"])
            .args(flags)
            .output()
            .unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
    }
}

#[test]
fn compare_complete_cli_payloads() {
    let s = Sandbox::new();
    let mut source = String::from("function persistOrder(order: string) {}\n");
    for i in 0..30 {
        source.push_str(&format!(
            "function submit{i}() {{ persistOrder('order') }}\n"
        ));
    }
    s.write("checkout-order-processing.ts", &source);
    s.write("other.ts", "function persistOrder(order: string) {}");
    for op in [
        "definitions",
        "references",
        "callers",
        "impact",
        "route",
        "callees",
    ] {
        let mut args = vec![if op == "callees" {
            "submit0"
        } else {
            "persistOrder"
        }];
        if op == "route" {
            args.extend(["--task", "references"]);
        }
        let text = report(&s, op, &args);
        let json = report(&s, op, &[&args[..], &["--json"]].concat());
        let agent = report(&s, op, &[&args[..], &["--format", "agent"]].concat());
        eprintln!(
            "{op}: text={} json={} agent={} bytes",
            text.len(),
            json.len(),
            agent.len()
        );
        assert!(!agent.contains("truncated") && !agent.contains("omitted"));
        if op == "definitions" {
            assert_eq!(agent.matches("function persistOrder").count(), 1);
            assert!(agent.contains("=#1"), "{agent}");
        } else if op == "callees" {
            assert!(agent.contains("1/1") && agent.contains("persistOrder"));
        } else {
            assert!(
                agent.contains("#30 ") && agent.len() < text.len() && agent.len() < json.len(),
                "{agent}"
            );
        }
    }
}

#[test]
fn find_agent_preserves_each_kind_and_rename_warnings() {
    let s = Sandbox::new();
    s.write("a.ts", "export function save() {}");
    s.write("b.ts", "import {save} from './a';\nsave()");
    let args = ["save", "--task", "rename", "--format", "agent"];
    let all = report(&s, "find", &args);
    assert!(
        all.contains("definition [declaration]")
            && all.contains("reference [spelling]")
            && all.contains("call [import]"),
        "{all}"
    );
    let one = report(
        &s,
        "find",
        &[&args[..], &["--expand", "2", "--budget", "1024"]].concat(),
    );
    assert!(
        one.contains("#2 2:1 call [import]")
            && one.contains("target ")
            && one.contains("Discovery only.")
            && !one.contains("#1 "),
        "{one}"
    );
}
