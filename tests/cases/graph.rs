use super::*;

fn query(s: &Sandbox, op: &str, name: &str, args: &[&str]) -> Value {
    let output = s
        .cmd()
        .arg(op)
        .arg(&s.root)
        .args([name, "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn rust_impact_follows_the_enclosing_impl_and_exact_position() {
    let s = Sandbox::new();
    s.write("index.rs", "pub fn refresh() {}");
    s.write(
        "a.rs",
        &format!(
            "fn unrelated() {{ {} }} fn outer() {{ unrelated() }}",
            "db.execute();".repeat(25)
        ),
    );
    s.write(
        "api.rs",
        r#"
        impl Ledger {
            fn execute(&self) { index::refresh(); }
            fn query(&self) { self.execute(); self.execute(); }
        }
        impl Db {
            fn execute(&self) {}
            fn query(&self) { self.execute(); }
            fn unrelated(&self) { self.query(); }
        }
    "#,
    );
    s.write("script.py", "def leak(): execute(); query(); refresh()");
    let v = query(&s, "impact", "refresh", &["--limit", "15"]);
    assert_eq!(v["truncated"], false, "{v}");
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    for row in &rows[1..] {
        assert_eq!(row["detail"], "self.execute");
        assert_eq!(row["target"]["receiver"], "Ledger");
        assert_eq!(row["target"]["line"], 3);
    }
    let v = query(&s, "callers", "execute", &["--limit", "4"]);
    assert_eq!(v["items"][0]["match"], "receiver");
    assert_eq!(v["items"][3]["match"], "name");
    assert_eq!(v["truncated"], true);
    let v = s.get("impact", "execute");
    assert!(!v["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "unrelated"));
}

#[test]
fn scoped_edges_bind_before_filtering_and_survive_aliases_and_cycles() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export function leaf(){ start() } function start(){ leaf() }",
    );
    s.write(
        "b.ts",
        "export function leaf(){ other() } function local(){ leaf() }",
    );
    s.write(
        "client.js",
        "import {leaf as use} from './a'; function action(){use()} function run(){action()}",
    );
    s.write(
        "other.ts",
        "import {leaf} from './b'; function action(){leaf()} function wrong(){action()}",
    );
    let from = ["--from", "a.ts"];
    let v = query(&s, "callers", "leaf", &from);
    assert_eq!(v["items"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["items"][0]["match"], "import");
    assert_eq!(v["items"][0]["target"]["path"], "a.ts");
    let v = query(&s, "callees", "leaf", &from);
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["target"]["name"], "start");
    let v = query(&s, "impact", "leaf", &from);
    assert_eq!(v["items"].as_array().unwrap().len(), 4, "{v}");
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["path"] == "a.ts" || r["path"] == "client.js"));
    let v = query(&s, "callers", "leaf", &["--from", "client.js"]);
    assert_eq!(v["items"], json!([]));
}

#[test]
fn mcp_scopes_call_queries_and_lsp_is_opt_in() {
    let s = Sandbox::new();
    s.write("a.ts", "function save(){ x.save() }");
    s.write("b.ts", "function save(){ y.save() }");
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for op in ["callers", "callees", "impact"] {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":op,"method":"tools/call","params":{"name":"astlynx","arguments":{"root":s.root,"op":op,"file":"a.ts","name":"save","verify_lsp":true,"provider":"no-such-provider"}}})).unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    let replies = String::from_utf8(output.stdout).unwrap();
    assert_eq!(replies.lines().count(), 3);
    for line in replies.lines() {
        let reply: Value = serde_json::from_str(line).unwrap();
        let v: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(v["items"][0]["match"], "name");
        assert!(v["items"][0]["verification"]["unavailable"].is_array());
        if reply["id"] == "callees" {
            assert_eq!(v["items"].as_array().unwrap().len(), 1);
        }
    }
    assert!(s.get("callers", "save")["items"][0]
        .get("verification")
        .is_none());
}

#[test]
fn same_line_methods_and_weak_cross_file_calls() {
    let s = Sandbox::new();
    s.write("a.ts", "function leaf(){} class A { act(){leaf()} run(){this.act()} } class B { act(){} run(){this.act()} }");
    s.write("b.ts", "function guess(){leaf()} function noise(){guess()}");
    let v = query(&s, "impact", "leaf", &["--from", "a.ts"]);
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    assert_eq!(rows[0]["match"], "local");
    assert_eq!(rows[1]["match"], "receiver");
    assert!(rows[1]["target"]["owner"]
        .as_str()
        .unwrap()
        .starts_with("A@"));
    assert_eq!(rows[2]["match"], "unique");
    assert_eq!(rows[2]["path"], "b.ts");
}

#[test]
fn diff_scopes_changed_declarations_and_keeps_weak_test_suggestions_separate() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write("storage.ts", "export function save(){db.read()}");
    s.write("theme.ts", "export function save(){paint()}");
    s.write(
        "theme.test.ts",
        "import {save} from './theme'; function check(){save()}",
    );
    s.write(
        "api.ts",
        "import {save} from './storage'; function run(){save()}",
    );
    s.write("client.ts", "function submit(){run()}");
    s.write("storage.test.ts", "function exercise(){submit()}");
    s.commit();
    s.write("storage.ts", "export function save(){db.insert()}");
    let result = s.changes("diff", &[]);
    assert_eq!(
        result["tests"],
        json!([{"path":"storage.test.ts","owner":"exercise"}]),
        "{result}"
    );
    assert_eq!(result["callers"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["callers"][0]["site"]["path"], "api.ts");
}

#[test]
fn scoped_edges_follow_reexports_to_the_original_declaration() {
    let s = Sandbox::new();
    s.write("impl.ts", "export function persist(){db.insert(1)}");
    s.write("barrel.ts", "export {persist as store} from './impl'");
    s.write(
        "client.ts",
        "import {store as save} from './barrel'; function submit(){save()}",
    );
    s.write("other.ts", "export function store(){}");
    s.write(
        "other-client.ts",
        "import {store} from './other'; function show(){store()}",
    );
    for op in ["impact", "callers"] {
        let v = query(&s, op, "persist", &["--from", "impl.ts"]);
        assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["items"][0]["detail"], "save");
        assert_eq!(v["items"][0]["target"]["path"], "impl.ts");
    }
    let v = s.get("callees", "submit");
    assert_eq!(v["items"][0]["target"]["name"], "persist");
    assert_eq!(v["items"][0]["match"], "import");
}

#[test]
fn impact_tracks_lexical_this_through_named_arrows_only() {
    let s = Sandbox::new();
    s.write("array.ts", "export function arrayInsert2() {}");
    s.write(
        "timer.ts",
        r#"import {arrayInsert2} from './array';
class TimerScheduler {
  add() { this.addToQueue() }
  private addToQueue() { arrayInsert2() }
  schedule() {
    const callback = () => { this.addToQueue() }
    const nested = () => () => this.addToQueue()
    const ordinary = function() { this.addToQueue() }
    setTimeout(function() { this.addToQueue() })
    function rebind(this: Other) { return () => this.addToQueue() }
    const obj = { run() { const callback = () => this.addToQueue() } }
    class Other { addToQueue() {} run() { const callback = () => this.addToQueue() } }
    callback()
  }
  static wrong() { const callback = () => this.addToQueue() }
}
class Other { addToQueue() {} run() { const callback = () => this.addToQueue() } }
class Rebound { addToQueue() {} run(this: Other) { const callback = () => this.addToQueue() } }
"#,
    );
    let args = ["--from", "array.ts", "--depth", "2"];
    let v = query(&s, "impact", "arrayInsert2", &args);
    let rows = v["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{v}");
    assert_eq!(rows[0]["depth"], 1);
    assert_eq!(rows[0]["parent"], Value::Null);
    assert_eq!(rows[2]["owner"], "callback@6:11");
    for (row, line) in rows[1..].iter().zip([3, 6, 7]) {
        assert_eq!(row["line"], line);
        assert_eq!(row["match"], "receiver");
        assert_eq!(row["target"]["line"], 4);
        assert_eq!(row["depth"], 2);
        assert_eq!(row["parent"], 1);
    }
    let callers = s.get("callers", "addToQueue");
    for line in [8, 9, 10, 11, 15, 18] {
        assert!(
            callers["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["line"] == line && r["match"] == "name"),
            "{callers}"
        );
    }
    for line in [12, 17] {
        assert!(
            callers["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["line"] == line && r["target"]["line"] == line),
            "{callers}"
        );
    }
    let callees = s.get("callees", "callback");
    assert!(callees["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["line"] == 6 && r["target"]["line"] == 4));
}

#[test]
fn impact_scope_limits_every_hop_before_paging_and_preserves_binding() {
    let s = Sandbox::new();
    fs::create_dir(s.root.join("src")).unwrap();
    fs::create_dir(s.root.join("src-extra")).unwrap();
    s.write("api.ts", "export function leaf(){}");
    s.write(
        "src-extra/early.ts",
        "import {leaf} from '../api'; export function outside(){leaf()}",
    );
    s.write("src/a.ts", "import {leaf} from '../api'; import {outside} from '../src-extra/early'; export function mid(){leaf()} function skip(){outside()}");
    s.write(
        "src/b.ts",
        "import {mid} from './a'; function entry(){mid()} function top(){entry()}",
    );
    let run = |depth: &str, limit: &str| {
        query(
            &s,
            "impact",
            "leaf",
            &[
                "--scope", "src/", "--from", "api.ts", "--depth", depth, "--limit", limit,
            ],
        )
    };
    let first = run("1", "1");
    assert_eq!(first["truncated"], false, "{first}");
    assert_eq!(first["items"][0]["path"], "src/a.ts");
    assert_eq!(first["items"][0]["depth"], 1);
    let limited = run("2", "1");
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["items"], first["items"]);
    let second = run("2", "2");
    assert_eq!(second["truncated"], false, "{second}");
    assert_eq!(second["items"][1]["parent"], 1);
    assert_eq!(second["items"][1]["depth"], 2);
    let all = query(&s, "impact", "leaf", &["--scope", "src"]);
    assert_eq!(all["items"].as_array().unwrap().len(), 3, "{all}");
    assert_eq!(all["items"][2]["parent"], 2);
    assert_eq!(all["items"][2]["depth"], 3);
    let default = s.get("impact", "leaf");
    assert_eq!(default["items"].as_array().unwrap().len(), 5);
    assert!(default["items"][0].get("depth").is_none());
    for flags in [
        vec![],
        vec!["--context", "0"],
        vec!["--max-tokens", "4096"],
        vec!["--format", "agent", "--expand", "2", "--max-tokens", "1024"],
    ] {
        let mut args = vec!["leaf", "--depth", "2", "--scope", "src/"];
        args.extend(flags);
        let text = report(&s, "impact", &args);
        assert!(text.contains("depth=2 parent=#1"), "{text}");
    }
}

#[test]
fn impact_rejects_unsafe_scopes_and_invalid_modes() {
    let s = Sandbox::new();
    s.write("a.ts", "function leaf(){}");
    std::os::unix::fs::symlink(s.dir.path(), s.root.join("escape")).unwrap();
    for scope in [
        "",
        "..",
        "escape",
        "a.ts",
        "missing",
        "/tmp",
        "a/../",
        "C:\\dir",
        "..\\repo",
        s.root.to_str().unwrap(),
    ] {
        assert!(
            !s.cmd()
                .arg("impact")
                .arg(&s.root)
                .args(["leaf", "--scope", scope])
                .output()
                .unwrap()
                .status
                .success(),
            "{scope}"
        );
    }
    for (op, args) in [
        ("impact", ["leaf", "--depth", "0"]),
        ("impact", ["leaf", "--depth", "33"]),
        ("impact", ["--changed", "--depth", "2"]),
        ("callers", ["leaf", "--scope", "."]),
    ] {
        assert!(!s
            .cmd()
            .arg(op)
            .arg(&s.root)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
}

#[test]
fn mcp_impact_preserves_parent_ranks_across_weak_sites_and_cycles() {
    let s = Sandbox::new();
    fs::create_dir(s.root.join("src")).unwrap();
    s.write("src/app.ts", "function leaf(){ top() } function early(){ unknown.leaf() } function mid(){ leaf() } function top(){ mid() }");
    s.write(
        "other.ts",
        "import { leaf } from './src/app'; function omitted(){ leaf() }",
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
    for depth in [
        json!(32),
        json!(1),
        json!(2),
        json!(0),
        json!("2"),
        Value::Null,
    ] {
        let args = json!({"root":s.root,"op":"impact","name":"leaf","depth":depth,"scope":"src/","format":if depth == 2 {"text"} else {"json"}});
        writeln!(
            input,
            "{}",
            json!({"id":2,"method":"tools/call","params":{"name":"astlynx","arguments":args}})
        )
        .unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].take())
        .collect();
    assert_eq!(replies.len(), 7);
    let schema = &replies[0]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(schema["scope"]["type"], "string");
    assert_eq!(schema["depth"]["maximum"], 32);
    let body = |i: usize| replies[i]["content"][0]["text"].as_str().unwrap();
    let full: Value = serde_json::from_str(body(1)).unwrap();
    let rows = full["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{full}");
    assert_eq!(rows[1]["parent"], 1);
    assert_eq!(rows[2]["parent"], 2);
    assert_eq!(rows[2]["depth"], 3);
    assert_eq!(rows[3]["match"], "name");
    assert_eq!(rows[3]["depth"], 1);
    assert_eq!(full["truncated"], false);
    let first: Value = serde_json::from_str(body(2)).unwrap();
    assert_eq!(first["items"], json!([rows[0], rows[3]]));
    assert!(body(3).contains("depth=2 parent=#1"));
    assert!(!body(3).contains("depth=3"));
    assert!(replies[4..].iter().all(|r| r["isError"] == true));
}

#[test]
fn scoped_impact_applies_the_directory_before_the_fact_window() {
    let s = Sandbox::new();
    fs::create_dir(s.root.join("src")).unwrap();
    s.write("noise.ts", &"obj.leaf();\n".repeat(4097));
    s.write("src/target.ts", "function leaf(){} function mid(){leaf()}");
    let v = query(&s, "impact", "leaf", &["--scope", "src/", "--limit", "1"]);
    assert_eq!(v["truncated"], false, "{v}");
    assert_eq!(v["items"][0]["path"], "src/target.ts");
}

#[test]
fn javascript_method_defaults_capture_this_but_parameters_named_self_do_not() {
    let s = Sandbox::new();
    s.write(
        "app.js",
        r#"class Store {
  save() {}
  start(cb = () => this.save()) {
    items.forEach((self) => self.save())
  }
}
class Shadowed {
  save() {}
  save = () => {}
  run() { const callback = () => this.save() }
}"#,
    );
    let v = s.get("callers", "save");
    assert_eq!(v["items"][0]["line"], 3, "{v}");
    assert_eq!(v["items"][0]["match"], "receiver");
    assert_eq!(v["items"][1]["match"], "name");
    assert_eq!(v["items"][2]["match"], "name", "{v}");
}

#[test]
fn computed_fields_can_shadow_lexical_this() {
    let s = Sandbox::new();
    for (n, key) in ["['save']", "[key]", "'save'", "['other']", "static [key]"]
        .iter()
        .enumerate()
    {
        s.write(&format!("store{n}.js"), &format!("class Store {{ save() {{}} {key} = () => {{}}; run() {{ const cb = () => this.save() }} }}"));
    }
    let page = s.get("callers", "save");
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "{page}");
    for row in rows {
        let strong = matches!(row["path"].as_str(), Some("store3.js" | "store4.js"));
        assert_eq!(row["match"] == "receiver", strong, "{row}");
    }
}
