use super::*;

#[test]
fn matches_show_original_lines_and_clamp_at_file_edges() {
    let s = Sandbox::new();
    let code = "  save('🦀', 42); // keep this\r\nfunction save() {}";
    s.write("app.ts", code);
    for op in ["callers", "references", "impact"] {
        let plain = s.get(op, "save");
        assert!(plain["items"][0].get("context").is_none());
        let mut v = s.query_with(&s.root, op, "save", &["--context", "0"]);
        assert_eq!(
            v["items"][0]
                .as_object_mut()
                .unwrap()
                .remove("context")
                .unwrap(),
            json!({"start_line":1,"lines":[code.lines().next().unwrap()]})
        );
        assert_eq!(plain, v);
        let text = report(&s, op, &["save", "--context", "1"]);
        assert!(
            text.contains("1 |   save('🦀', 42); // keep this\n  2 | function save() {}"),
            "{text}"
        );
        assert!(text.contains("inferred"));
    }
}

#[test]
fn effects_follow_the_terminal_site_and_do_not_pollute_memos() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        "function run() { store(); missing() }\nfunction store() {\n  db.insert('one');\n}",
    );
    let query = |args: &[&str]| s.query_with(&s.root, "effects", "run", args);
    let compact = query(&["--context", "1", "--summary", "--limit", "1"]);
    assert_eq!(compact["summary"]["unknown_omitted"], 1);
    let e = &compact["effects"][0];
    assert_eq!(e["site"]["line"], 3);
    assert_eq!(
        e["context"],
        json!({"start_line":2,"lines":["function store() {","  db.insert('one');","}"]})
    );
    assert!(e.get("chain").is_none());
    let plain = s.get("effects", "run");
    assert_eq!(plain["cached"], true);
    assert!(plain["effects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e.get("context").is_none()));
    let full = query(&["--context", "0"]);
    assert!(full.get("summary").is_none());
    assert!(full["effects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["context"]["lines"][0] == "  db.insert('one');"
            && e["chain"].as_array().unwrap().len() == 2));
    s.write(
        "app.ts",
        "function run() { store(); missing() }\nfunction store() {\n  db.insert('two');\n}",
    );
    let text = report(&s, "effects", &["run", "--context", "0", "--expand", "1"]);
    assert!(
        text.contains("3 |   db.insert('two');") && text.contains("1 unknown"),
        "{text}"
    );
    let unknown = query(&["--context", "0", "--confidence", "unknown"]);
    assert_eq!(
        unknown["effects"][0]["context"]["lines"][0],
        "function run() { store(); missing() }"
    );
}

#[test]
fn budgets_keep_traversal_and_omission_signals_separate() {
    let s = Sandbox::new();
    s.write(
        "call.ts",
        &format!(
            "function save() {{}}\nfunction run() {{\n{}{} }}",
            "save('é');\n".repeat(80),
            "plugin.call('🦀');\n".repeat(300)
        ),
    );
    fs::write(s.root.join("invalid.ts"), [255]).unwrap();
    for (op, name) in [
        ("references", "save"),
        ("impact", "save"),
        ("callers", "save"),
        ("effects", "run"),
    ] {
        let args = [name, "--limit", "40", "--context", "2", "--budget", "1024"];
        let text = report(&s, op, &args);
        assert!(
            text.len() <= 1024 && text.contains("budget truncated"),
            "{text}"
        );
        let raw = report(&s, op, &[&args[..], &["--json"]].concat());
        assert!(raw.len() <= 1024);
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["truncated"], true, "{v}");
        if op == "effects" {
            assert_eq!(v["summary"]["budget_truncated"], true);
            assert!(v["summary"]["unknown_omitted"].as_u64().unwrap() > 0);
            assert_eq!(v["summary"]["skipped"], 1);
        } else {
            assert_eq!(v["budget_truncated"], true);
            assert_eq!(v["skipped_omitted"], 1);
            assert_eq!(v["evidence"], "inferred");
            assert_eq!(v["omitted"], 40 - v["items"].as_array().unwrap().len());
        }
    }
}

#[test]
fn mcp_context_schema_formats_and_errors() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        "function run() {\n  db.insert(42)\n}\nrun('specific');",
    );
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"id":1,"method":"tools/list"})).unwrap();
    for mut args in [
        json!({"op":"callers","context":0}),
        json!({"op":"references","context":1,"format":"text"}),
        json!({"op":"impact","context":0,"budget":1024}),
        json!({"op":"effects","context":0,"summary":true,"format":"text"}),
        json!({"op":"callers","context":"auto"}),
        json!({"op":"references","context":"auto","format":"text"}),
        json!({"op":"impact","context":"auto","budget":1024}),
        json!({"op":"effects","context":"auto","summary":true,"format":"text"}),
        json!({"op":"effects","context":"AUTO"}),
        json!({"op":"callees","context":"auto"}),
        json!({"op":"impact","context":"auto","changed":true}),
        json!({"op":"effects","context":null}),
        json!({"op":"effects","context":"0"}),
        json!({"op":"callers","context":0.5}),
        json!({"op":"callers","context":11}),
        json!({"op":"callers","context":-1}),
        json!({"op":"callers","context":0,"summary":true}),
        json!({"op":"callees","context":0}),
        json!({"op":"impact","context":0,"changed":true}),
    ] {
        args["root"] = json!(s.root);
        args["name"] = json!("run");
        writeln!(
            input,
            "{}",
            json!({"id":2,"method":"tools/call","params":{"name":"astlynx","arguments":args}})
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
    assert_eq!(replies.len(), 20);
    let schema = &replies[0]["tools"][0]["inputSchema"]["properties"]["context"];
    assert_eq!(schema["oneOf"][1]["const"], "auto");
    let schema = &schema["oneOf"][0];
    assert_eq!(schema["type"], "integer");
    assert_eq!(schema["minimum"], 0);
    assert_eq!(schema["maximum"], 10);
    for (i, r) in replies.iter().enumerate().skip(1) {
        assert_eq!(r["isError"], i > 8, "{r}");
        let text = r["content"][0]["text"].as_str().unwrap();
        match i {
            1 | 3 | 5 | 7 => assert_eq!(
                serde_json::from_str::<Value>(text).unwrap()["items"][0]["context"]["lines"][0],
                "run('specific');"
            ),
            2 | 6 => assert!(text.contains("4 | run('specific');")),
            4 | 8 => assert!(text.contains("2 |   db.insert(42)")),
            _ => {}
        }
    }
}

#[test]
fn context_read_cost() {
    let s = Sandbox::new();
    s.write("api.ts", "export function save(value: number) {}\n");
    for i in 0..3 {
        s.write(
            &format!("use{i}.ts"),
            &format!(
                "import {{save}} from './api';\n{}save({i});\n",
                "// unrelated code\n".repeat(40)
            ),
        );
    }
    let plain = report(&s, "callers", &["save", "--json"]);
    let contextual = report(&s, "callers", &["save", "--json", "--context", "0"]);
    let result: Value = serde_json::from_str(&contextual).unwrap();
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let mut files = 0;
    let mut matches = 0;
    for row in rows {
        let source = fs::read_to_string(s.root.join(row["path"].as_str().unwrap())).unwrap();
        files += source.len();
        let line = source
            .lines()
            .nth(row["line"].as_u64().unwrap() as usize - 1)
            .unwrap();
        matches += line.len() + 1;
        assert_eq!(row["context"]["lines"], json!([line]));
    }
    println!(
        "plain={} context={} follow_up_reads={} full_files={} exact_lines={}",
        plain.len(),
        contextual.len(),
        rows.len(),
        files,
        matches
    );
    assert!(plain.len() < contextual.len() && contextual.len() < plain.len() + files);
}

#[test]
fn unavailable_source_keeps_the_match_and_unknown_evidence() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        &format!("function run() {{}}\nrun(); // {}\n", "x".repeat(4096)),
    );
    let v = s.query_with(&s.root, "callers", "run", &["--context", "0"]);
    assert_eq!(v["items"][0]["context"]["unavailable"], "window too large");
    assert_eq!(v["items"][0]["line"], 2);
    let unknown = s.query_with(
        &s.root,
        "effects",
        "missing",
        &["--context", "0", "--summary"],
    );
    assert_eq!(
        unknown["effects"][0]["context"]["unavailable"],
        "no project site"
    );
    assert_eq!(unknown["effects"][0]["evidence"], "unknown");
    assert_eq!(unknown["summary"]["unknown"], 1);
    let text = report(&s, "effects", &["missing", "--context", "0"]);
    assert!(text.contains("context unavailable") && text.contains("unknown"));
    for args in [
        ["--context", "11"],
        ["--context", "-1"],
        ["--context", "no"],
    ] {
        assert!(!s
            .cmd()
            .arg("references")
            .arg(&s.root)
            .arg("run")
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
}

#[test]
fn context_tracks_multiline_call_and_escapes_paths() {
    let s = Sandbox::new();
    s.write("odd\u{1b}[1m.ts", "function start() { obj\n  .run(); }\n");
    for (op, name) in [("callers", "run"), ("impact", "run"), ("effects", "start")] {
        let v = s.query_with(&s.root, op, name, &["--context", "0"]);
        let key = if op == "effects" { "effects" } else { "items" };
        assert_eq!(
            v[key][0]["context"],
            json!({"start_line":2,"lines":["  .run(); }"]}),
            "{v}"
        );
        let text = report(&s, op, &[name, "--context", "0"]);
        assert!(text.contains("2 |   .run(); }"), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
    }
}

#[test]
fn auto_shares_alias_imports_and_calls_without_changing_matches() {
    let s = Sandbox::new();
    s.write("api.ts", "export function save() {}");
    let import = "import {\n  save as write\n} from './api';";
    let repeated = "write(1); write(2);";
    let multiline = "write(\n  nested(')'), // )\n  42\n);";
    s.write(
        "app.ts",
        &format!("{import}\n// unrelated\n{repeated}\n{multiline}"),
    );
    for (op, name, first) in [
        ("callers", "save", 0),
        ("impact", "save", 0),
        ("references", "write", 1),
    ] {
        let mut v = s.query_with(&s.root, op, name, &["--context", "auto"]);
        let items = v["items"].as_array_mut().unwrap();
        assert_eq!(items.len(), first + 3);
        assert_eq!(items[first]["context"]["lines"], json!([repeated]));
        assert_eq!(
            items[first + 1]["context"],
            json!({"shared":5,"import":{"shared":1}})
        );
        assert_eq!(
            items[first + 2]["context"]["lines"],
            json!(multiline.lines().collect::<Vec<_>>())
        );
        for item in items {
            item.as_object_mut().unwrap().remove("context");
        }
        assert_eq!(v, s.get(op, name));
        let text = report(&s, op, &[name, "--context", "auto"]);
        assert_eq!(text.matches("save as write").count(), 1, "{text}");
        assert_eq!(text.matches(repeated).count(), 1, "{text}");
        assert!(!text.contains("unrelated"));
        let agent = [name, "--context", "auto", "--format", "agent"];
        let grouped = report(&s, op, &agent);
        assert!(grouped.contains("see window at line 5"), "{grouped}");
        assert_eq!(grouped.matches("save as write").count(), 1, "{grouped}");
        let single = report(
            &s,
            op,
            &[
                &agent[..],
                &["--expand", &(first + 2).to_string(), "--max-tokens", "2048"],
            ]
            .concat(),
        );
        assert!(
            single.contains("save as write")
                && single.contains(repeated)
                && !single.contains("see window"),
            "{single}"
        );
        let one = s.query_with(
            &s.root,
            op,
            name,
            &[
                "--context",
                "auto",
                "--max-tokens",
                "2048",
                "--expand",
                &(first + 2).to_string(),
            ],
        );
        let context = &one["items"][0]["context"];
        assert_eq!(context["lines"], json!([repeated]));
        assert_eq!(
            context["import"],
            json!({"start_line":1,"lines":import.lines().collect::<Vec<_>>()})
        );
    }
}

#[test]
fn auto_widens_ambiguous_names_and_merges_overlaps() {
    let s = Sandbox::new();
    s.write("a.ts", "export function save() {}");
    s.write("b.ts", "export function save() {}");
    s.write("use.ts","// outside\nfunction run() {\n  // before\n  save(1);\n  save(2);\n  // after\n}\n// outside");
    for op in ["callers", "references", "impact"] {
        let v = s.query_with(&s.root, op, "save", &["--context", "auto"]);
        let first = &v["items"][0];
        if op != "references" {
            assert_eq!(first["match"], "name");
        }
        assert_eq!(
            first["context"],
            json!({"start_line":2,"lines":["function run() {","  // before","  save(1);","  save(2);","  // after","}"]}),
            "{v}"
        );
        assert_eq!(v["items"][1]["context"], json!({"shared":2}));
    }
}

#[test]
fn auto_effects_follow_multiline_calls_and_keep_filtered_windows() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        "function run() {\n  db\n    .insert(\n      '🦀)'\n    );\n  missing(); db.insert(2);\n}",
    );
    let full = s.query_with(&s.root, "effects", "run", &["--context", "auto"]);
    assert_eq!(full["effects"].as_array().unwrap().len(), 3, "{full}");
    assert_eq!(full.to_string().matches("🦀").count(), 1);
    for args in [
        vec!["--confidence", "unknown"],
        vec!["--expand", "2"],
        vec!["--expand", "3"],
    ] {
        let v = s.query_with(
            &s.root,
            "effects",
            "run",
            &[&["--context", "auto"][..], &args].concat(),
        );
        let context = &v["effects"][0]["context"];
        assert!(
            context["lines"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "  missing(); db.insert(2);"),
            "{v}"
        );
    }
    let plain = s.get("effects", "run");
    assert_eq!(plain["cached"], true);
    assert!(plain["effects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e.get("context").is_none()));
}

#[test]
fn auto_respects_window_and_payload_limits() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        &format!(
            "function save() {{}}\nsave(\n{});\nsave(); // {}\n{}",
            "  1,\n".repeat(30),
            "x".repeat(4096),
            "save(); save();\n".repeat(25)
        ),
    );
    let v = s.query_with(&s.root, "callers", "save", &["--context", "auto"]);
    assert_eq!(
        v["items"][0]["context"],
        json!({"start_line":2,"lines":["save("]})
    );
    assert_eq!(v["items"][1]["context"]["unavailable"], "window too large");
    for flag in ["--budget", "--max-tokens"] {
        let raw = report(
            &s,
            "callers",
            &["save", "--context", "auto", flag, "1024", "--json"],
        );
        assert!(raw.len() <= 1024);
        let v: Value = serde_json::from_str(&raw).unwrap();
        if flag == "--budget" {
            assert_eq!(v["budget_truncated"], true);
        } else {
            assert_eq!(v["summary"]["context_omitted"], true);
            assert!(!raw.contains("\"shared\""));
        }
    }
}

#[test]
fn auto_selects_the_outer_call_after_a_multiline_receiver() {
    let s = Sandbox::new();
    s.write("app.ts", "function run() {\n  client()\n    .save(\n      'one',\n      'two',\n      'three'\n    );\n}");
    for (op, name) in [
        ("callers", "save"),
        ("references", "save"),
        ("impact", "save"),
        ("effects", "run"),
    ] {
        let v = s.query_with(&s.root, op, name, &["--context", "auto"]);
        let key = if op == "effects" { "effects" } else { "items" };
        let lines = &v[key][0]["context"]["lines"];
        assert!(
            lines.as_array().unwrap().iter().any(|l| l == "    );"),
            "{v}"
        );
        assert!(
            lines.as_array().unwrap().iter().any(|l| l == "  client()"),
            "{v}"
        );
    }
}

#[test]
fn auto_bounds_shared_and_import_windows_across_files() {
    let s = Sandbox::new();
    s.write("api.ts", "export function save() {}");
    for i in 0..20 {
        s.write(
            &format!("use{i}.ts"),
            &format!(
                "import {{save as write}} from './api'; // {}\nwrite(1); write(2); // {}\n",
                "i".repeat(1500),
                "x".repeat(2500)
            ),
        );
    }
    let v = s.query_with(&s.root, "callers", "save", &["--context", "auto"]);
    let mut bytes = 0;
    let mut limited = false;
    for pair in v["items"].as_array().unwrap().chunks_exact(2) {
        for row in pair {
            let context = &row["context"];
            if context.get("unavailable").is_some() {
                limited = true;
            } else {
                bytes += context.to_string().len();
            }
        }
        if pair[1]["context"]["shared"] == 2 {
            assert_eq!(pair[0]["context"]["start_line"], 2);
            assert_eq!(pair[0]["path"], pair[1]["path"]);
        }
    }
    assert!(
        limited && bytes <= 64 * 1024 && bytes > 60 * 1024,
        "{bytes}"
    );
}

#[test]
fn auto_finds_terminal_call_after_clipped_receiver() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        &format!(
            "function run() {{ client('{}')\n.a()\n.b()\n.c()\n.save(\n  42\n); }}",
            "x".repeat(340)
        ),
    );
    let v = s.query_with(&s.root, "callers", "save", &["--context", "auto"]);
    let lines = &v["items"][0]["context"]["lines"];
    assert_eq!(lines[4], ".save(", "{v}");
    assert_eq!(lines[5], "  42", "{v}");
}
