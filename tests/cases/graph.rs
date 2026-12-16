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
