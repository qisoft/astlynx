use super::*;

fn find(s: &Sandbox, task: &str, args: &[&str]) -> Value {
    let mut flags = vec!["--task", task];
    flags.extend_from_slice(args);
    s.query_with(&s.root, "find", "save", &flags)
}

fn sites(page: &Value, kind: &str) -> Vec<(String, u64)> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == kind)
        .map(|r| {
            (
                r["path"].as_str().unwrap().to_owned(),
                r["line"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn one_read_separates_alias_calls_imports_and_homonyms() {
    let s = Sandbox::new();
    let files = [
        ("orders.ts","// Store an order\nexport function save(id: number) { return id }"),
        ("checkout.ts","import { save } from './orders'\nexport function checkout() {\n  return save(42)\n}"),
        ("retry.ts","import { save as store } from './orders'\nexport function retry() {\n  return store(7)\n}"),
        ("theme.ts","export function save() {}\nexport function repaint(){save()}"),
        ("other.ts","import { save } from './theme'\nsave()"),
        ("entry.ts","import { checkout } from './checkout'\nimport { retry } from './retry'\nimport { repaint } from './theme'\nexport function run() {\n  checkout()\n  retry()\n  repaint()\n}\n// save(42)\nconst sample = 'save(42)'"),
    ];
    for (path, text) in files {
        s.write(path, text);
    }
    let limited = find(&s, "locate", &["--limit", "1"]);
    assert_eq!(limited["ambiguity"], "multiple definitions");
    assert_eq!(limited["truncated"], true);
    assert!(limited["warnings"][0].as_str().unwrap().contains("--from"));
    let from = ["--from", "orders.ts"];
    let defs = find(&s, "locate", &from);
    assert_eq!(sites(&defs, "definition"), [("orders.ts".into(), 2)]);
    let refs = find(&s, "references", &from);
    assert_eq!(refs["ambiguity"], "one indexed definition");
    assert_eq!(refs["truncated"], false);
    assert_eq!(refs["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        sites(&refs, "call"),
        [("checkout.ts".into(), 3), ("retry.ts".into(), 3)]
    );
    assert_eq!(
        sites(&refs, "reference"),
        [("checkout.ts".into(), 1), ("retry.ts".into(), 1)]
    );
    assert_eq!(refs["items"][2]["detail"], "store");
    assert_eq!(refs["items"][2]["match"], "import");
    assert_eq!(refs["items"][2]["context"]["lines"][0], "return store(7)");
    assert_eq!(refs["items"][2]["target"]["path"], "orders.ts");
    assert_eq!(
        sites(&find(&s, "impact", &from), "impact"),
        [
            ("checkout.ts".into(), 3),
            ("retry.ts".into(), 3),
            ("entry.ts".into(), 5),
            ("entry.ts".into(), 6)
        ]
    );
    let rename = find(&s, "rename", &from);
    assert_eq!(rename["items"], refs["items"]);
    assert!(rename.get("token").is_none() && rename.get("edits").is_none());
    assert!(rename["warnings"][0]
        .as_str()
        .unwrap()
        .contains("Discovery"));
    for (path, text) in files {
        assert_eq!(fs::read_to_string(s.root.join(path)).unwrap(), text);
    }
    let missing = find(&s, "references", &["--from", "entry.ts"]);
    assert_eq!(missing["items"], json!([]));
    assert_eq!(missing["ambiguity"], "unresolved");
}

#[test]
fn dedup_uses_byte_columns_and_distinguishes_callback_references() {
    let s = Sandbox::new();
    s.write("app.ts","function save() {}\n'🦀'; save(); save();\nobj\n   .save();\nconst cb = save;\n[1].map(save);");
    let v = find(&s, "references", &[]);
    assert_eq!(
        sites(&v, "call"),
        [
            ("app.ts".into(), 2),
            ("app.ts".into(), 2),
            ("app.ts".into(), 4)
        ],
        "{v}"
    );
    assert_eq!(v["items"][1]["column"], 9);
    assert_eq!(v["items"][2]["column"], 17);
    assert_eq!(v["items"][3]["column"], 5);
    assert_eq!(v["items"][3]["match"], "name");
    assert_eq!(sites(&v, "reference"), [("app.ts".into(), 5)]);
    assert_eq!(sites(&v, "callback"), [("app.ts".into(), 6)]);
    let small = find(&s, "references", &["--limit", "1"]);
    assert_eq!(small["truncated"], true);
    assert_eq!(sites(&small, "reference"), [("app.ts".into(), 5)]);
}

#[test]
fn gaps_limits_and_read_only_validation_are_visible() {
    let s = Sandbox::new();
    let deep = format!("{}save(){}", "(".repeat(260), ")".repeat(260));
    s.write("a.ts", &deep);
    s.write("b.ts", &deep);
    s.write("large.ts", &" ".repeat((2 << 20) + 1));
    let page = find(&s, "rename", &["--limit", "1"]);
    assert_eq!(page["incomplete"], true);
    assert_eq!(page["coverage_truncated"], true);
    assert_eq!(page["partial_extraction"][0]["path"], "a.ts");
    assert_eq!(page["summary"]["skipped"], 1);
    s.write(
        "x.ts",
        &format!("function save(){{}}\n{}", "save();\n".repeat(40)),
    );
    for args in [
        vec!["--task", "rename", "replacement"],
        vec!["--task", "references", "--verify-lsp"],
        vec!["--task", "impact", "--depth", "2"],
        vec!["--task", "locate", "--limit", "0"],
        vec!["--task", "references", "--max-tokens", "127"],
        vec!["--task", "references", "--from", ""],
        vec!["--task", "bad"],
        vec![],
    ] {
        let o = s
            .cmd()
            .arg("find")
            .arg(&s.root)
            .arg("save")
            .args(args)
            .output()
            .unwrap();
        assert!(!o.status.success());
    }
    for (option, max) in [
        ("--max-tokens", 128),
        ("--max-tokens", 1500),
        ("--budget", 1024),
    ] {
        for json in [true, false] {
            let mut cmd = s.cmd();
            cmd.arg("find").arg(&s.root).args([
                "save",
                "--task",
                "references",
                option,
                &max.to_string(),
            ]);
            if json {
                cmd.arg("--json");
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success());
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(text.len() <= max, "{text}");
            assert!(
                text.contains(if option == "--budget" {
                    "budget"
                } else {
                    "max_tokens"
                }),
                "{text}"
            );
            if json {
                let v: Value = serde_json::from_str(&text).unwrap();
                if max > 128 {
                    assert_eq!(v["summary"]["budget_truncated"], true);
                    assert!(v["summary"]["omitted"].as_u64().unwrap() > 0);
                }
            }
        }
    }
}

#[test]
fn mcp_and_cli_share_task_scope_validation_and_output() {
    let s = Sandbox::new();
    s.write("a.py", "def save(): pass\nsave()");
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
        json!({}),
        json!({"format":"text"}),
        json!({"max_tokens":128}),
        json!({"file":null}),
        json!({"new_name":"bad","task":"rename"}),
        json!({"token":"invalid"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args =
            json!({"op":"find","root":s.root,"name":"save","task":"references","file":"a.py"});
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
    assert_eq!(replies.len(), 7);
    assert!(
        replies[0]["tools"][0]["inputSchema"]["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("find"))
    );
    let msg = |i: usize| replies[i]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(msg(1)).unwrap(),
        find(&s, "references", &["--from", "a.py"])
    );
    let cli = s
        .cmd()
        .arg("find")
        .arg(&s.root)
        .args(["save", "--task", "references", "--from", "a.py"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(cli.stdout).unwrap(),
        format!("{}\n", msg(2))
    );
    assert!(msg(2).contains("a.py:2:1  save()"));
    assert!(msg(3).len() < 128 && msg(3).contains("max_tokens"));
    for r in &replies[4..] {
        assert_eq!(r["isError"], true);
    }
}

#[test]
fn scoped_barrel_alias_uses_original_token_and_keeps_reexport() {
    let s = Sandbox::new();
    s.write("store.ts", "export function save() {}");
    s.write("barrel.ts", "export { save as persist } from './store'");
    s.write(
        "client.ts",
        "import { persist as resave } from './barrel'\nresave()",
    );
    let v = find(&s, "rename", &["--from", "store.ts"]);
    assert_eq!(sites(&v, "call"), [("client.ts".into(), 2)]);
    assert_eq!(v["items"][1]["column"], 1);
    assert_eq!(v["items"][1]["detail"], "resave");
    assert_eq!(sites(&v, "reference"), [("barrel.ts".into(), 1)]);
}

#[test]
fn discovery_preserves_injected_spelling_and_external_candidates() {
    let s = Sandbox::new();
    s.write("store.ts", "export function save() {}");
    let source = "import { save } from './store';\nfunction f() { const deps = {write: save}; deps.write() }";
    s.write("consumer.ts", source);
    s.write(
        "external.ts",
        "import { save } from 'external-package';\nsave()",
    );
    let v = find(&s, "references", &[]);
    assert!(
        sites(&v, "reference").contains(&("external.ts".into(), 2)),
        "{v}"
    );
    let v = find(&s, "rename", &["--from", "store.ts"]);
    let calls = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "call")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1, "{v}");
    assert_eq!(calls[0]["detail"], "write");
    assert_eq!(
        calls[0]["column"],
        source.lines().nth(1).unwrap().rfind("write").unwrap() + 1
    );
    assert_eq!(calls[0]["target"]["path"], "store.ts");
}
