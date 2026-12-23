use astlynx::{parser::Module, Ledger};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{tempdir, TempDir};
#[path = "cases/agent.rs"]
mod agent;
#[path = "cases/context.rs"]
mod context;
#[path = "cases/control.rs"]
mod control;
#[path = "cases/conversions.rs"]
mod conversions;
#[path = "cases/cross_check.rs"]
mod cross_check;
#[path = "cases/edit.rs"]
mod edit;
#[path = "cases/evidence.rs"]
mod evidence;
#[path = "cases/find.rs"]
mod find;
#[path = "cases/graph.rs"]
mod graph;
#[path = "cases/inspect.rs"]
mod inspect;
#[path = "cases/later.rs"]
mod later;
#[path = "cases/objects.rs"]
mod objects;
#[path = "cases/outcomes.rs"]
mod outcomes;
#[path = "cases/platform.rs"]
mod platform;
#[path = "cases/refusals.rs"]
mod refusals;
#[path = "cases/results.rs"]
mod results;
#[path = "cases/rounds.rs"]
mod rounds;
#[path = "cases/route.rs"]
mod route;
#[path = "cases/semantics.rs"]
mod semantics;
#[path = "cases/settling.rs"]
mod settling;

struct Sandbox {
    dir: TempDir,
    root: PathBuf,
}
impl Sandbox {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&root).unwrap();
        Self { dir, root }
    }
    fn write(&self, file: &str, s: &str) {
        fs::write(self.root.join(file), s).unwrap()
    }
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_astlynx"));
        cmd.env("ASTLYNX_HOME", self.dir.path().join("state"));
        cmd
    }
    fn at(&self, root: &Path, op: &str, name: &str) -> Value {
        self.query_with(root, op, name, &[])
    }
    fn query_with(&self, root: &Path, op: &str, name: &str, flags: &[&str]) -> Value {
        let o = self
            .cmd()
            .arg(op)
            .arg(root)
            .args([name, "--json"])
            .args(flags)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn get(&self, op: &str, name: &str) -> Value {
        self.at(&self.root, op, name)
    }
    fn limited(&self, op: &str, name: &str, limit: &str) -> Value {
        self.query_with(&self.root, op, name, &["--limit", limit])
    }
    fn stop(&self) {
        assert!(self.cmd().arg("stop").output().unwrap().status.success())
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        self.stop();
    }
}
fn kinds(v: &Value) -> Vec<&str> {
    v["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}
#[test]
fn stop_acknowledges_after_releasing_the_daemon_lock() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let s = Sandbox::new();
    s.write("app.ts", "function load(){db.insert(42)}");
    s.get("index", "");
    let home = s.dir.path().join("state");
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(home.join("lock"))
        .unwrap();
    let mut socket = UnixStream::connect(home.join("sock")).unwrap();
    writeln!(socket, "{}", json!({"op":"stop"})).unwrap();
    let mut reply = String::new();
    BufReader::new(socket).read_line(&mut reply).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&reply).unwrap()["ok"]["stopped"],
        true
    );
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    drop(lock);
    assert_eq!(s.get("status", "")["parsed"], 0);
}

#[test]
fn changes_propagate_and_survive_restart() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function top(){middle()}\nfunction middle(){leaf()}",
    );
    s.write("b.ts", "function leaf(){db.insert(1)}");
    let a = s.get("effects", "top");
    assert_eq!(kinds(&a), ["db.write"]);
    assert_eq!(a["effects"][0]["chain"].as_array().unwrap().len(), 3);
    assert_eq!(s.get("effects", "top")["cached"], true);
    s.write("c.ts", "function unrelated(){fetch('')}");
    assert_eq!(s.get("effects", "top")["cached"], true);
    s.write("b.ts", "function leaf(){db.select(1)}");
    assert_eq!(kinds(&s.get("effects", "top")), ["db.read"]);
    s.stop();
    assert_eq!(s.get("status", "")["parsed"], 0);
    assert_eq!(s.get("effects", "top")["cached"], true);
    fs::rename(s.root.join("b.ts"), s.root.join("new.ts")).unwrap();
    assert_eq!(
        s.get("effects", "top")["effects"][0]["chain"][2]["path"],
        "new.ts"
    );
    fs::remove_file(s.root.join("new.ts")).unwrap();
    assert_eq!(kinds(&s.get("effects", "top")), ["unresolved"]);
    s.write("new.ts", "function leaf(){db.select(1)}");
    assert_eq!(kinds(&s.get("effects", "top")), ["db.read"]);
    s.write("Cargo.lock", "changed");
    assert_eq!(s.get("effects", "top")["cached"], false);
    s.get("clean", "");
    assert_eq!(s.get("index", "")["parsed"], 3);
}
#[test]
fn evidence_and_boundaries() {
    let s = Sandbox::new();
    s.write(
        "logic.js",
        r#"
 function assign(){state.x = 7; db.update(7)}
 function inc(){state.x++; bus.emit("x");bus.emit("x")}
 function rec(){rec(); plugin.run(); other()}
 function pureLooking(){return "fetch(); db.insert()"} // inc()
 function fetch(){return 1}
 function local(){fetch()}
 function protocol(){db.transaction(); Date.now(); Math.random(); fs.writeFile(); throw Error()}
 "#,
    );
    let a = s.get("idempotence", "assign");
    assert_eq!(a["properties"]["idempotence"]["evidence"], "unknown");
    assert!(kinds(&a).contains(&"mutation.assign"));
    let b = s.get("effects", "inc");
    assert_eq!(kinds(&b).iter().filter(|x| **x == "event").count(), 2);
    assert!(kinds(&b).contains(&"mutation.increment"));
    for k in ["cycle", "dispatch", "unresolved"] {
        assert!(kinds(&s.get("effects", "rec")).contains(&k))
    }
    for k in ["transaction", "time", "random", "fs.write", "error"] {
        assert!(kinds(&s.get("effects", "protocol")).contains(&k))
    }
    assert!(kinds(&s.get("purity", "local")).is_empty());
    let quiet = s.get("purity", "pureLooking");
    assert_eq!(quiet["properties"]["purity"]["evidence"], "unknown");
    assert!(s.get("references", "inc")["items"]
        .as_array()
        .unwrap()
        .is_empty());
    s.write(".astlynx.json",r#"{"models":{"plugin.run":["network"]},"contracts":{"inc":{"purity":true,"idempotence":true,"invariants":["x > 0"]}}}"#);
    let b = s.get("invariants", "inc");
    assert_eq!(b["possible_conflicts"], json!(["purity", "idempotence"]));
    assert_eq!(b["properties"]["invariants"]["evidence"], "declared");
    assert!(kinds(&s.get("effects", "rec")).contains(&"network"));
    s.write("other.js", "function rec(){}");
    assert_eq!(kinds(&s.get("effects", "rec")), ["unresolved"]);
}
#[test]
fn language_matrix() {
    let s = Sandbox::new();
    for (file, src, name) in [
        (
            "a.py",
            "def python_fn() -> int: return helper()",
            "python_fn",
        ),
        ("a.rs", "fn rust_fn() -> i32 { helper() }", "rust_fn"),
        (
            "a.cs",
            "class Test { int CsFn() {return helper();} }",
            "CsFn",
        ),
        ("a.tsx", "const View = () => <div>{helper()}</div>", "View"),
        (
            "a.jsx",
            "function Widget(){return <p>{helper()}</p>}",
            "Widget",
        ),
        ("a.ts", "function typed():number{return helper()}", "typed"),
        ("a.js", "function js(){return helper()}", "js"),
    ] {
        s.write(file, src);
        assert_eq!(s.get("definitions", name)["items"][0]["path"], file);
        assert_eq!(
            s.get("callees", name)["items"][0]["name"],
            "helper",
            "{file}"
        );
    }
    assert_eq!(
        s.get("callers", "helper")["items"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        s.get("impact", "helper")["items"].as_array().unwrap().len(),
        7
    );
    assert_eq!(s.get("types", "typed")["items"][0]["detail"], ":number");
    s.write(
        "api.ts",
        "import {helper} from './a'; interface Port {} class Adapter implements Port {}",
    );
    assert_eq!(s.get("imports", "")["items"][0]["path"], "api.ts");
    assert_eq!(
        s.get("implementations", "Port")["items"][0]["path"],
        "api.ts"
    );
    s.write("bad.py", "def broken(:");
    assert!(!s.get("diagnostics", "")["items"]
        .as_array()
        .unwrap()
        .is_empty());
}
#[test]
fn concurrent_roots_and_mcp() {
    let s = Sandbox::new();
    let other = s.dir.path().join("second");
    fs::create_dir(&other).unwrap();
    s.write("a.py", "def work(): return db.insert(1)");
    fs::write(other.join("a.py"), "def work(): return db.read(1)").unwrap();
    std::thread::scope(|scope| {
        for i in 0..10 {
            let (root, kind) = if i % 2 == 0 {
                (&s.root, "db.write")
            } else {
                (&other, "db.read")
            };
            let s = &s;
            scope.spawn(move || assert_eq!(kinds(&s.at(root, "effects", "work")), [kind]));
        }
    });
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for (i, root) in [json!(s.root), json!(other), Value::Null]
        .into_iter()
        .enumerate()
    {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":"astlynx","arguments":{"root":root,"op":"effects","name":"work"}}})).unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    assert!(lines.next().unwrap().contains("db.write"));
    assert!(lines.next().unwrap().contains("db.read"));
    assert!(lines.next().unwrap().contains("absolute project"));
}
#[test]
fn add_language_and_missing_provider() {
    let s = Sandbox::new();
    s.write("sample.pys", "def extension(): return 42");
    let mut db = Ledger::new(s.dir.path().to_owned());
    db.modules.push(Module {
        id: "demo",
        extract: Some(|tree, _, facts| {
            assert_eq!(tree.kind(), "module");
            for f in facts.iter_mut().filter(|f| f.kind == "definitions") {
                f.detail = "demo signature".into();
            }
        }),
        extensions: &["pys"],
        grammar: || tree_sitter_python::LANGUAGE.into(),
        definitions: &["function_definition"],
        calls: &["call"],
    });
    assert_eq!(
        db.query(&json!({"root":s.root,"op":"definitions","name":"extension"}))
            .unwrap()["items"][0]["line"],
        1
    );
    assert_eq!(
        db.query(&json!({"root":s.root,"op":"symbols"})).unwrap()["items"][0]["detail"],
        "demo signature"
    );
    fs::write(
        s.dir.path().join("providers.json"),
        r#"[{"language":"demo","command":"missing-demo-provider","version":"1"}]"#,
    )
    .unwrap();
    let resp = db
        .query(&json!({"root":s.root,"op":"lsp","method":"definition","file":"sample.pys"}))
        .unwrap();
    assert_eq!(resp["unavailable"][0], "missing-demo-provider missing");
}

#[test]
fn git_worktree_overlays_and_branch_switch() {
    let s = Sandbox::new();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&s.root)
            .args([
                "-c",
                "user.name=Sample",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    s.write("lib.ts", "export function work(){db.read()}");
    git(&["add", "."]);
    git(&["commit", "-m", "base"]);
    let initial = s.get("index", "");
    let other = s.dir.path().canonicalize().unwrap().join("other");
    git(&["worktree", "add", "--detach", other.to_str().unwrap()]);
    let second = s.at(&other, "index", "");
    assert_eq!(second["base"], initial["base"]);
    assert_eq!(second["parsed"], 0);
    fs::write(other.join("lib.ts"), "export function work(){db.insert()}").unwrap();
    fs::write(other.join("extra.ts"), "function extra(){}").unwrap();
    assert_eq!(s.at(&other, "status", "")["delta"], 2);
    assert_eq!(kinds(&s.at(&other, "effects", "work")), ["db.write"]);
    assert_eq!(kinds(&s.get("effects", "work")), ["db.read"]);
    git(&["switch", "-c", "feature"]);
    s.write("lib.ts", "export function work(){bus.emit()}");
    git(&["commit", "-am", "update"]);
    assert_ne!(s.get("status", "")["base"], initial["base"]);
    assert_eq!(kinds(&s.get("effects", "work")), ["event"]);
    git(&["switch", "main"]);
    assert_eq!(kinds(&s.get("effects", "work")), ["db.read"]);
    assert_eq!(kinds(&s.at(&other, "effects", "work")), ["db.write"]);
}
#[test]
fn initializer_unknowns_and_limits() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function top(){const result=leaf(); return result} function leaf(){db.increment()}",
    );
    let v = s.get("effects", "top");
    assert_eq!(v["effects"][0]["direct"], false);
    assert!(kinds(&v).contains(&"mutation.increment"));
    s.write("a.py", "def verify(x):\n    assert x>0\n    return x\n");
    assert_eq!(kinds(&s.get("invariants", "verify")), ["invariant.check"]);
    s.write(
        "b.ts",
        &(0..40)
            .map(|i| format!("function f{i}(){{f{}()}}\n", i + 1))
            .collect::<String>(),
    );
    let v = s.get("effects", "f0");
    assert_eq!(v["truncated"], true);
    assert!(kinds(&v).contains(&"incomplete"));
}

#[test]
fn callees_limit_counts_calls_across_homonyms() {
    let s = Sandbox::new();
    s.write(
        "x.ts",
        "class A { go() {} } class B { go() {} } class C { go() { db.insert(7) } }",
    );
    let one = s.limited("callees", "go", "1");
    assert_eq!(one["items"][0]["name"], "insert");
    assert_eq!(one["truncated"], false);
    assert_eq!(one, s.limited("callees", "go", "10"));

    s.write(
        "y.ts",
        "class D { go() {} } class E { go() { db.select(7) } }",
    );
    let page = s.limited("callees", "go", "1");
    assert_eq!(page["items"], one["items"]);
    assert_eq!(page["truncated"], true);
    let full = s.limited("callees", "go", "2");
    assert_eq!(full["items"][1]["name"], "select");
    assert_eq!(full["truncated"], false);
}

#[test]
fn callers_limit_counts_only_matching_imports() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "import {save} from 'external'; function skip(){save(); save()}",
    );
    s.write("db.ts", "export function save(){}");
    s.write(
        "x.ts",
        "import {save as store} from './db'; function first(){store()}",
    );
    for op in ["callers", "impact"] {
        let one = s.limited(op, "save", "1");
        assert_eq!(one["items"][0]["path"], "x.ts");
        assert_eq!(one["truncated"], false);
    }
    s.write(
        "y.ts",
        "import {save} from './db'; function second(){save()}",
    );
    for op in ["callers", "impact"] {
        let page = s.limited(op, "save", "1");
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["path"], "x.ts");
        assert_eq!(page["truncated"], true);
    }
}

#[test]
fn imports_and_language_boundaries() {
    let s = Sandbox::new();
    s.write(
        "main.ts",
        "import { update as save } from './db'; function action(){save();foreign()}",
    );
    s.write("db.ts", "export function update(){db.write()}");
    s.write("lib.py", "def foreign(): return time.time()");
    let v = s.get("effects", "action");
    assert!(kinds(&v).contains(&"db.write"), "{v}");
    assert!(kinds(&v).contains(&"unresolved"));
    assert!(!kinds(&v).contains(&"time"));
    assert_eq!(s.get("callers", "update")["items"][0]["detail"], "save");
}

#[test]
fn dirty_first_scan_uses_commit_as_base() {
    let s = Sandbox::new();
    s.write("a.py", "def work(): return 1");
    s.write("old.py", "x=1");
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec!["commit", "-qm", "fixture"],
    ] {
        assert!(Command::new("git")
            .current_dir(&s.root)
            .args([
                "-c",
                "user.name=Sample",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    s.write("a.py", "def work(): return 2");
    s.write("new.py", "def helper(): pass");
    fs::remove_file(s.root.join("old.py")).unwrap();
    assert_eq!(s.get("index", "")["delta"], 3);
}

#[test]
fn external_imports_do_not_call_unrelated_wrappers() {
    let s = Sandbox::new();
    s.write(
        "wrapper.ts",
        "import { useQuery as lib } from 'vendor'; export function useQuery(){lib(); db.write()}",
    );
    s.write(
        "client.ts",
        "import { useQuery } from 'vendor'; export function run(){useQuery()}",
    );
    let v = s.get("effects", "run");
    assert_eq!(kinds(&v), ["external"], "{v}");
    assert_eq!(v["effects"][0]["module"], "vendor");
    assert!(!kinds(&s.get("effects", "useQuery")).contains(&"cycle"));
    assert!(s.get("impact", "useQuery")["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(s.get("callees", "run")["items"][0]["name"], "useQuery");
    s.write(
        "client.ts",
        "import { useQuery } from './wrapper'; export function run(){useQuery()}",
    );
    assert!(kinds(&s.get("effects", "run")).contains(&"db.write"));
}

#[test]
fn web_crypto_randomness_is_qualified() {
    let s = Sandbox::new();
    s.write("key.ts","function key(){return crypto.getRandomValues(new Uint8Array(8))[0]} function other(){service.getRandomValues()}");
    let v = s.get("determinism", "key");
    assert!(kinds(&v).contains(&"random"));
    assert!(v["properties"]["determinism"]["risk"].is_string());
    assert!(!kinds(&s.get("effects", "other")).contains(&"random"));
}

#[test]
fn valid_modern_typescript_and_invalid_syntax() {
    let s = Sandbox::new();
    s.write("types.ts", "export type * from './model'");
    s.write(
        "view.tsx",
        "const Box = styled.div<{size:number}>``; const view = <p>One & two</p>",
    );
    s.write(
        "load.ts",
        "async function load(){return await original<typeof import('example')>()}",
    );
    let v = s.get("diagnostics", "");
    assert_eq!(v["items"], json!([]));
    assert!(!v["partial_extraction"].as_array().unwrap().is_empty());
    s.write("bad.ts", "function bad( { return 1;");
    assert_eq!(s.get("diagnostics", "")["items"][0]["path"], "bad.ts");
}

#[test]
fn workspace_paths_and_barrel_exports() {
    let s = Sandbox::new();
    s.write(
        "tsconfig.base.json",
        r#"{"compilerOptions":{"paths":{"@shared/*":["./lib/*"],"@api":["./lib/index.ts"]}}}"#,
    );
    fs::create_dir(s.root.join("lib")).unwrap();
    s.write("lib/db.ts", "export function save(){db.write()}");
    s.write("lib/index.ts", "export * from './db'");
    s.write(
        "client.ts",
        "import { save as store } from '@shared/db'; export function direct(){store()}",
    );
    s.write(
        "client2.ts",
        "import {save} from '@api'; export function barrel(){save()}",
    );
    assert_eq!(
        s.get("callers", "save")["items"].as_array().unwrap().len(),
        2
    );
    for name in ["direct", "barrel"] {
        assert_eq!(kinds(&s.get("effects", name)), ["db.write"]);
    }
    s.write("lib/index.ts", "export * from './other'");
    assert_eq!(kinds(&s.get("effects", "barrel")), ["external"]);
    s.write("tsconfig.base.json", "{}");
    assert_eq!(kinds(&s.get("effects", "direct")), ["external"]);
}

fn package(root: &Path, version: &str, body: &str) {
    let dir = root.join("node_modules/@demo/util");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("package.json"),json!({"name":"@demo/util","version":version,"exports":{".":{"types":"./index.d.ts","import":"./index.js","require":"./legacy.cjs"},"./private":null,"./tools/*":"./*.js"}}).to_string()).unwrap();
    fs::write(
        dir.join("index.js"),
        "export { run as work } from './impl.js';",
    )
    .unwrap();
    fs::write(dir.join("impl.js"), body).unwrap();
    fs::write(
        dir.join("legacy.cjs"),
        "exports.work = function(){Date.now()}",
    )
    .unwrap();
    fs::write(dir.join("private.js"), "export function work(){db.write()}").unwrap();
    fs::write(dir.join("unused.js"), "garbage").unwrap();
}
#[test]
fn lazy_imports_are_versioned_shared_and_fresh() {
    let s = Sandbox::new();
    let source = "import { work as task } from '@demo/util'; export function app(){task()}";
    s.write("app.ts", source);
    let js = "export function run(){helper()} function helper(){fetch('/api')}";
    package(&s.root, "1.0.0", js);
    assert_eq!(s.get("index", "")["files"], 1);
    assert!(s.get("definitions", "helper")["items"]
        .as_array()
        .unwrap()
        .is_empty());
    let v = s.get("effects", "app");
    assert_eq!(kinds(&v), ["network"], "{v}");
    assert_eq!(v["library_cache"]["parsed"], 2);
    assert_eq!(v["libraries"][0]["version"], "1.0.0");
    assert_eq!(v["effects"][0]["chain"].as_array().unwrap().len(), 3);
    let other = s.dir.path().join("other");
    package(&other, "1.0.0", js);
    fs::write(other.join("app.ts"), source).unwrap();
    s.stop();
    assert_eq!(s.at(&other, "effects", "app")["library_cache"]["reused"], 2);
    package(&other, "1.0.0", "export function run(){Date.now()}");
    assert_eq!(kinds(&s.at(&other, "effects", "app")), ["time"]);
    assert_eq!(kinds(&s.get("effects", "app")), ["network"]);
    package(&other, "2.0.0", "export function run(){Math.random()}");
    let v = s.at(&other, "effects", "app");
    assert_eq!(v["libraries"][0]["version"], "2.0.0");
    assert_eq!(kinds(&v), ["random"]);
}

fn report(s: &Sandbox, op: &str, args: &[&str]) -> String {
    let output = s.cmd().arg(op).arg(&s.root).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn compact_views_preserve_memo_and_unfiltered_risks() {
    let s = Sandbox::new();
    s.write("main.ts","function run(){plugin.work(); missing(); Date.now(); save(); helper()} function save(){db.write(); bus.emit('ok')}");
    s.write("helper.test.ts", "function helper(){fetch('/test')}");
    fs::write(s.root.join("invalid.ts"), [255]).unwrap();
    s.write(
        ".astlynx.json",
        r#"{"contracts":{"run":{"idempotence":true}}}"#,
    );
    let compact =
        |op, args: &[&str]| -> Value { serde_json::from_str(&report(&s, op, args)).unwrap() };
    let v = compact(
        "idempotence",
        &["run", "--summary", "--limit", "1", "--json"],
    );
    assert_eq!(kinds(&v), ["event"]);
    assert_eq!(v["effects"][0]["site"]["path"], "main.ts");
    assert_eq!(v["effects"][0]["depth"], 1);
    assert!(v["effects"][0].get("chain").is_none());
    assert_eq!(v["summary"]["unknown"], 2);
    assert_eq!(v["summary"]["unknown_omitted"], 2);
    assert_eq!(v["summary"]["skipped"], 1);
    assert_eq!(v["skipped"][0], "invalid.ts");
    assert_eq!(v["truncated"], false);
    let full = s.get("effects", "run");
    assert_eq!(full["cached"], true);
    assert!(full.get("summary").is_none());
    assert_eq!(v["summary"]["omitted"], kinds(&full).len() - 1);
    assert!(full["effects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["chain"].is_array()));

    let expanded = compact("idempotence", &["run", "--expand", "1", "--json"]);
    assert_eq!(kinds(&expanded), ["event"]);
    assert_eq!(expanded["effects"][0]["chain"].as_array().unwrap().len(), 2);
    let direct = compact(
        "effects",
        &["run", "--depth", "0", "--confidence", "unknown", "--json"],
    );
    assert_eq!(direct["effects"].as_array().unwrap().len(), 2);
    assert_eq!(direct["summary"]["unknown_omitted"], 0);
    let next = compact(
        "idempotence",
        &["run", "--expand", "2", "--limit", "1", "--json"],
    );
    assert_eq!(next["effects"][0]["rank"], 2);
    assert_eq!(kinds(&next), ["db.write"]);
    let writes = compact(
        "effects",
        &[
            "run",
            "--only",
            "network,db.write",
            "--exclude-tests",
            "--json",
        ],
    );
    assert_eq!(kinds(&writes), ["db.write"]);
    let empty = compact(
        "idempotence",
        &["run", "--only", "event", "--depth", "0", "--json"],
    );
    assert!(kinds(&empty).is_empty());
    assert_eq!(empty["summary"]["filtered"], empty["summary"]["total"]);
    assert_eq!(empty["possible_conflicts"], json!(["idempotence"]));
    assert!(empty["properties"]["idempotence"]["risk"].is_string());
    let text = report(&s, "effects", &["run", "--limit", "1"]);
    assert_eq!(text.lines().filter(|l| l.starts_with('#')).count(), 1);
    for marker in [
        "omitted",
        "2 unknown",
        "invalid.ts",
        "possible conflict",
        "Syntax only",
    ] {
        assert!(text.contains(marker), "{text}");
    }
}

#[test]
fn budgets_preserve_uncertainty_and_whole_rows() {
    let s = Sandbox::new();
    s.write(
        "many.ts",
        &format!(
            "function run(){{db.write();{}}}",
            "plugin.run();\n".repeat(300)
        ),
    );
    let args = ["run", "--limit", "4"];
    let text = report(&s, "effects", &args);
    assert_eq!(text.lines().filter(|l| l.starts_with('#')).count(), 4);
    assert!(text.lines().count() <= 11, "{text}");
    assert!(text.contains("traversal truncated=true"));
    let bounded = report(
        &s,
        "effects",
        &["run", "--json", "--budget", "2048", "--limit", "500"],
    );
    assert!(bounded.len() <= 2048);
    let v: Value = serde_json::from_str(&bounded).unwrap();
    assert_eq!(v["truncated"], true);
    assert_eq!(v["summary"]["budget_truncated"], true);
    assert_eq!(kinds(&v)[0], "db.write");
    assert_eq!(
        v["summary"]["omitted"],
        v["summary"]["total"].as_u64().unwrap() as usize - kinds(&v).len()
    );

    s.write(
        ".astlynx.json",
        &json!({"contracts":{"run":{"purity":true,"invariants":["🍀".repeat(1500)]}}}).to_string(),
    );
    for flag in ["--summary", "--json"] {
        let out = report(&s, "effects", &["run", flag, "--budget", "1024"]);
        assert!(out.len() <= 1024);
        assert!(out.contains("purity") && out.contains("unknown") && out.contains("Syntax only"));
        if flag == "--json" {
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["summary"]["budget_truncated"], true);
            assert_eq!(v["possible_conflicts"], json!(["purity"]));
            assert_eq!(v["truncated"], true);
        }
    }
    for (flag, n) in [
        ("--limit", "0"),
        ("--limit", "501"),
        ("--budget", "999"),
        ("--budget", "1048577"),
        ("--depth", "33"),
        ("--expand", "0"),
        ("--confidence", "likely"),
        ("--only", "event,"),
    ] {
        assert!(!s
            .cmd()
            .arg("effects")
            .arg(&s.root)
            .args(["run", flag, n])
            .output()
            .unwrap()
            .status
            .success());
    }
}

#[test]
fn compact_dependency_mcp_schema_and_validation() {
    let s = Sandbox::new();
    package(
        &s.root,
        "1",
        "export function run(){helper()} function helper(){fetch('/api')}",
    );
    let args = json!({"root":s.root,"op":"dependency","module":"@demo/util","name":"work","limit":1,"summary":true,"budget":4096});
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
        &args,
        &json!({"root":s.root,"op":"effects","name":"run","budget":-1}),
    ] {
        writeln!(
            input,
            "{}",
            json!({"id":2,"method":"tools/call","params":{"name":"astlynx","arguments":q}})
        )
        .unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let schema = &replies[0]["result"]["tools"][0]["inputSchema"]["properties"];
    for key in [
        "summary",
        "limit",
        "only",
        "exclude_tests",
        "depth",
        "confidence",
        "expand",
        "budget",
    ] {
        assert!(schema[key].is_object());
    }
    assert_eq!(replies[2]["result"]["isError"], true);
    let body = replies[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(body.len() <= 4096);
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(kinds(&v), ["network"]);
    assert_eq!(v["libraries"].as_array().unwrap().len(), 1);
    assert_eq!(v["summary"]["libraries_omitted"], 1);
    assert!(v["summary"]["library_calls_omitted"].as_u64().unwrap() > 0);
    assert!(v.get("library_calls").is_none());
    let cli: Value = serde_json::from_str(&report(
        &s,
        "dependency",
        &["@demo/util", "work", "--limit", "1", "--summary", "--json"],
    ))
    .unwrap();
    assert_eq!(cli["summary"], v["summary"]);
    assert_eq!(cli["effects"], v["effects"]);
}

#[test]
fn dependency_cli_and_mcp_respect_exports_and_maps() {
    let s = Sandbox::new();
    package(&s.root, "1", "export function run(){fetch('/api')}");
    let query = |module: &str, name: &str, args: &[&str]| -> Value {
        let o = s
            .cmd()
            .arg("dependency")
            .arg(&s.root)
            .args([module, name, "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    assert_eq!(
        kinds(&query("@demo/util/private", "work", &[])),
        ["external"]
    );
    assert_eq!(
        kinds(&query("@demo/util/tools/impl", "run", &[])),
        ["network"]
    );
    assert_eq!(
        kinds(&query("@demo/util", "work", &["--require"])),
        ["time"]
    );
    let sub = s.root.join("sub");
    package(&sub, "2", "export function run(){db.read()}");
    s.write(
        "sub/app.ts",
        "import task from '@demo/util'; export function app(){task()}",
    );
    s.write(
        "sub/node_modules/@demo/util/index.js",
        "export default () => Math.random();\n//# sourceMappingURL=out.map",
    );
    s.write("sub/node_modules/@demo/util/out.map",r#"{"version":3,"sources":["src.ts"],"sourcesContent":["const random = () => Math.random()"],"names":[],"mappings":"AAAA"}"#);
    let v = s.get("effects", "app");
    assert_eq!(kinds(&v), ["random"], "{v}");
    assert_eq!(v["libraries"][0]["original"]["line"], 1);
    assert_eq!(v["libraries"][0]["original"]["source"], "src.ts");
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(),"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"astlynx","arguments":{"root":s.root,"op":"dependency","file":"sub/app.ts","module":"@demo/util","name":"default"}}})).unwrap();
    let out = child.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["libraries"][0]["version"], "2");
    assert_eq!(kinds(&result), ["random"]);
}

#[test]
fn dependency_cross_package_cycle_and_late_install() {
    let s = Sandbox::new();
    s.write(
        "app.js",
        "import {work} from '@demo/util'; function app(){work()}",
    );
    assert_eq!(kinds(&s.get("effects", "app")), ["external"]);
    package(
        &s.root,
        "1",
        "import {send} from 'transport'; export function run(){send()}",
    );
    fs::create_dir_all(s.root.join("node_modules/transport")).unwrap();
    s.write(
        "node_modules/transport/package.json",
        r#"{"name":"transport","version":"3","main":"index.js"}"#,
    );
    s.write(
        "node_modules/transport/index.js",
        "export * from './transport.js'",
    );
    s.write(
        "node_modules/transport/transport.js",
        "import {work} from '@demo/util'; export function send(){fetch('/');work()}",
    );
    let v = s.get("effects", "app");
    assert_eq!(kinds(&v), ["network", "cycle"], "{v}");
    assert_eq!(v["libraries"][1]["package"], "transport");
    fs::remove_dir_all(s.root.join("node_modules/transport")).unwrap();
    assert_eq!(kinds(&s.get("effects", "app")), ["external"]);
}

#[test]
fn concurrent_dependency_cache_writers() {
    let s = Sandbox::new();
    s.get("index", "");
    let barrier = std::sync::Barrier::new(6);
    std::thread::scope(|scope| {
        for i in 0..6 {
            let root = s.dir.path().join(format!("repo-{i}"));
            package(&root, "1", "export function run(){fetch('/api')}");
            let (s, barrier) = (&s, &barrier);
            scope.spawn(move || {
                barrier.wait();
                let result = s
                    .cmd()
                    .arg("dependency")
                    .arg(root)
                    .args(["@demo/util", "work", "--json"])
                    .output()
                    .unwrap();
                let v: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(kinds(&v), ["network"], "{v}");
            });
        }
    });
}

#[test]
fn upgrade_reuses_state_and_prefers_astlynx_config() {
    let s = Sandbox::new();
    let home = s.dir.path();
    let legacy = home.join(".semledger");
    s.write("app.js", "function app(){plugin.run()}");
    s.write(
        ".semledger.json",
        r#"{"models":{"plugin.run":["network"]}}"#,
    );
    let command = || {
        let mut cmd = s.cmd();
        cmd.env("HOME", home)
            .env_remove("ASTLYNX_HOME")
            .env_remove("SEMLEDGER_HOME");
        cmd
    };
    let effects = |cmd: &mut Command| {
        let out = cmd
            .arg("effects")
            .arg(&s.root)
            .args(["app", "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let first = effects(command().env("SEMLEDGER_HOME", &legacy));
    assert!(command().arg("stop").output().unwrap().status.success());
    assert_eq!(kinds(&first), ["network"]);
    let cached = effects(&mut command());
    assert_eq!(cached["cached"], true);
    assert!(!home.join(".astlynx").exists());
    s.write(".astlynx.json", r#"{"models":{"plugin.run":["time"]}}"#);
    assert_eq!(kinds(&effects(&mut command())), ["time"]);
    assert!(command().arg("stop").output().unwrap().status.success());
    assert_eq!(
        effects(s.cmd().env("SEMLEDGER_HOME", &legacy))["cached"],
        false
    );
}

#[test]
fn scoped_definitions_imported_calls_and_memo_isolation() {
    let s = Sandbox::new();
    s.write("lib.ts", "export function chance(){return Math.random()}");
    s.write("other.ts", "export function chance(){return Date.now()}");
    s.write(
        "client.ts",
        "import { chance } from './lib.js'; function run(){return chance()}",
    );
    assert_eq!(kinds(&s.get("effects", "chance")), ["unresolved"]);
    assert_eq!(kinds(&s.get("effects", "run")), ["random"]);
    assert_eq!(s.get("callers", "chance")["items"][0]["path"], "client.ts");
    assert_eq!(s.get("impact", "chance")["items"][0]["path"], "client.ts");
    let scoped = |op: &str, path: &str| {
        let out = s
            .cmd()
            .arg(op)
            .arg(&s.root)
            .args(["chance", "--from", path, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(kinds(&scoped("effects", "other.ts")), ["time"]);
    assert_eq!(
        scoped("definitions", "lib.ts")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(kinds(&s.get("effects", "chance")), ["unresolved"]);
    s.write("lib.ts", "export function chance(){fetch('/api')}");
    assert_eq!(kinds(&s.get("effects", "run")), ["network"]);
    s.write("lib.js", "export const unrelated = 1;");
    assert_eq!(kinds(&s.get("effects", "run")), ["external"]);
}

#[test]
fn secrets_randomness_requires_python_import() {
    let s = Sandbox::new();
    s.write(
        "one.py",
        "import secrets\ndef token(): return secrets.choice('abc')",
    );
    s.write(
        "two.py",
        "def unrelated(secrets): return secrets.choice('abc')",
    );
    s.write("other.js", "function js(){secrets.choice('abc')}");
    assert_eq!(kinds(&s.get("effects", "token")), ["random"]);
    for other in ["unrelated", "js"] {
        assert_eq!(kinds(&s.get("effects", other)), ["dispatch"]);
    }
}

#[test]
fn git_delta_and_scan_cache_follow_checkout_rules() {
    let s = Sandbox::new();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&s.root)
            .args([
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@example.org",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "-q"]);
    s.write(".gitattributes", "*.js text eol=crlf\n");
    s.write(".gitignore", "hidden/\n");
    fs::create_dir(s.root.join("hidden")).unwrap();
    s.write("hidden/code.js", "function tracked(){}\r\n");
    s.write("big.ts", &" ".repeat(2 * 1024 * 1024 + 1));
    git(&["add", "-f", "."]);
    git(&["commit", "-qm", "fixture"]);
    let v = s.get("index", "");
    assert_eq!(v["skipped"], json!(["big.ts"]));
    assert_eq!(v["delta"], 0);
    assert_eq!(
        s.get("definitions", "tracked")["items"][0]["path"],
        "hidden/code.js"
    );
    s.write("hidden/code.js", "function changed(){}\r\n");
    assert_eq!(s.get("status", "")["delta"], 1);
    s.write("hidden/extra.js", "function extra(){}");
    assert_eq!(s.get("definitions", "extra")["items"], json!([]));
    s.write(".gitignore", "other/\n");
    assert_eq!(
        s.get("definitions", "extra")["items"][0]["path"],
        "hidden/extra.js"
    );
    fs::rename(s.root.join("hidden/extra.js"), s.root.join("moved.js")).unwrap();
    assert_eq!(
        s.get("definitions", "extra")["items"][0]["path"],
        "moved.js"
    );
    fs::remove_file(s.root.join("moved.js")).unwrap();
    assert_eq!(s.get("definitions", "extra")["items"], json!([]));
}

#[test]
fn legacy_facts_survive_upgrade_and_vacuum() {
    let s = Sandbox::new();
    s.write("app.ts", "function app(){fetch('/api')}");
    s.get("index", "");
    s.stop();
    let db = s.dir.path().join("state/ledger-v1.sqlite");
    let c = rusqlite::Connection::open(&db).unwrap();
    c.execute_batch("BEGIN;
        CREATE TABLE legacy_facts AS SELECT b.id AS blob,t.kind,t.name,t.owner,t.line,t.col,t.detail FROM facts t JOIN blobs b ON b.seq=t.blob;
        DROP TABLE facts;
        ALTER TABLE legacy_facts RENAME TO facts;
        CREATE TABLE legacy_blobs AS SELECT id,summary,oid FROM blobs;
        DROP TABLE blobs;
        ALTER TABLE legacy_blobs RENAME TO blobs;
        PRAGMA user_version=0;
        COMMIT;").unwrap();
    drop(c);
    assert_eq!(s.get("status", "")["parsed"], 0);
    assert_eq!(s.get("compact", "")["checkpoint_busy"], false);
    assert_eq!(kinds(&s.get("effects", "app")), ["network"]);
    s.write("app.ts", "function app(){Date.now()}");
    assert_eq!(kinds(&s.get("effects", "app")), ["time"]);
}

fn manage(s: &Sandbox, args: &[&str]) -> Value {
    let output = s.cmd().args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn language_packages_reload_without_a_daemon_restart() {
    let s = Sandbox::new();
    s.write(
        "app.go",
        "package app\nfunc Wrapper() { Clock() }\nfunc Clock() { time.Now() }",
    );
    s.write("a.py", "def python_fn(): pass");
    let pid = s.get("doctor", "")["pid"].clone();
    let initial = s.get("index", "");
    assert_eq!(initial["parsed"], 1);
    assert_eq!(initial["delta"], 0);
    assert_eq!(s.get("definitions", "Clock")["items"], json!([]));
    manage(&s, &["install", "examples/go"]);
    assert_eq!(s.get("index", "")["parsed"], 1);
    assert_eq!(kinds(&s.get("effects", "Wrapper")), ["time"]);
    assert_eq!(s.get("effects", "Wrapper")["cached"], true);
    s.write("go.mod", "module example");
    assert_eq!(s.get("effects", "Wrapper")["cached"], false);
    let pack = s.dir.path().join("pack");
    fs::create_dir(&pack).unwrap();
    for file in ["grammar.wasm", "language.toml", "syntax.toml"] {
        fs::copy(Path::new("examples/go").join(file), pack.join(file)).unwrap();
    }
    fs::write(
        pack.join("effects.toml"),
        "[models]\n\"time.Now\" = \"custom\"",
    )
    .unwrap();
    let dir = pack.to_str().unwrap();
    manage(&s, &["install", dir]);
    assert_eq!(kinds(&s.get("effects", "Wrapper")), ["custom"]);
    fs::create_dir(pack.join("queries")).unwrap();
    fs::write(pack.join("queries/test.scm"), "(invalid_go_node) @call").unwrap();
    assert!(!s
        .cmd()
        .args(["install", dir])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(kinds(&s.get("effects", "Wrapper")), ["custom"]);
    manage(&s, &["language", "remove", "python"]);
    assert_eq!(s.get("definitions", "python_fn")["items"], json!([]));
    manage(&s, &["install", "languages/python"]);
    assert_eq!(s.get("definitions", "python_fn")["items"][0]["line"], 1);
    manage(&s, &["language", "restore", "python"]);
    assert_eq!(s.get("doctor", "")["pid"], pid);
    s.stop();
    assert_eq!(kinds(&s.get("effects", "Wrapper")), ["custom"]);
    manage(&s, &["language", "remove", "go"]);
    assert_eq!(s.get("definitions", "Clock")["items"], json!([]));
}

#[test]
fn extension_query_and_wasm_analyzer_share_the_function_scope() {
    let s = Sandbox::new();
    let pack = s.dir.path().join("demo");
    fs::create_dir_all(pack.join("queries")).unwrap();
    fs::copy("examples/go/grammar.wasm", pack.join("grammar.wasm")).unwrap();
    fs::write(
        pack.join("language.toml"),
        "api=1\nid='demo'\nversion='1'\ngrammar='go'\nextensions=['demo']",
    )
    .unwrap();
    fs::write(
        pack.join("queries/defs.scm"),
        "(function_declaration name: (identifier) @definition) @scope",
    )
    .unwrap();
    let source = "package app\nfunc Custom(){ sample() }";
    s.write("app.demo", source);
    let i = source.find("sample").unwrap();
    let data = json!([{"kind":"model","name":"random","start":i,"end":i+6}]).to_string();
    let encoded = data
        .bytes()
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>();
    let wat = format!(
        r#"(module (memory (export "memory") 1)
        (data (i32.const 4096) "{encoded}")
        (func (export "analyze") (param i32) (result i64) i64.const {}))"#,
        (4096u64 << 32) | data.len() as u64
    );
    fs::write(pack.join("analyzer.wasm"), wat::parse_str(wat).unwrap()).unwrap();
    let path = pack.to_str().unwrap();
    manage(&s, &["install", path]);
    let result = s.get("effects", "Custom");
    assert_eq!(kinds(&result), ["random"]);
    assert_eq!(result["effects"][0]["chain"][0]["line"], 2);
    fs::write(
        pack.join("analyzer.wasm"),
        wat::parse_str(r#"(module (import "env" "host" (func)))"#).unwrap(),
    )
    .unwrap();
    assert!(!s
        .cmd()
        .args(["install", path])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn provider_only_package_needs_no_parser_or_compiled_language_id() {
    let s = Sandbox::new();
    let dir = s.dir.path().join("provider");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("language.toml"),
        "api=1\nid='toy'\nversion='1'\nextensions=['toy']",
    )
    .unwrap();
    fs::write(
        dir.join("providers.toml"),
        "[[providers]]\ncommand='missing-toy-lsp'",
    )
    .unwrap();
    manage(&s, &["install", dir.to_str().unwrap()]);
    s.write("test.toy", "hello");
    assert_eq!(s.get("index", "")["parsed"], 0);
    let response = manage(
        &s,
        &[
            "lsp",
            s.root.to_str().unwrap(),
            "test.toy",
            "1",
            "1",
            "hover",
            "--json",
        ],
    );
    assert_eq!(response["language"], "toy");
    assert_eq!(response["unavailable"][0], "missing-toy-lsp missing");
    fs::write(
        dir.join("language.toml"),
        "api=1\nid='other'\nversion='1'\nextensions=['rs']",
    )
    .unwrap();
    assert!(!s
        .cmd()
        .arg("install")
        .arg(dir)
        .output()
        .unwrap()
        .status
        .success());
}

#[path = "cases/monorepo.rs"]
mod monorepo;

fn path(s: &Sandbox, args: &[&str]) -> Value {
    let mut query = vec!["path", s.root.to_str().unwrap(), "--json"];
    query.extend_from_slice(args);
    manage(s, &query)
}

#[test]
fn paths_reuse_bindings_and_keep_effect_memo_separate() {
    let s = Sandbox::new();
    s.write("app.ts", "import {save as persist} from './db';\nfunction run(){submit(); leaf()}\nfunction submit(){persist()}\nfunction leaf(){}");
    s.write("db.ts", "export function save(){db.insert(1)}");
    s.write("other.ts", "export function save(){fetch('/api')}");
    assert_eq!(kinds(&s.get("effects", "run")), ["db.write"]);
    let leaf = path(&s, &["run", "leaf"]);
    assert_eq!(leaf["chain"][0]["definition"]["line"], 4);
    assert_eq!(path(&s, &["run", "run"])["chain"], json!([]));
    let save = path(&s, &["run", "save"]);
    assert_eq!(save["source"]["line"], 2);
    assert_eq!(save["chain"][0]["definition"]["name"], "submit");
    assert_eq!(save["chain"][1]["via"], "persist");
    assert_eq!(save["chain"][1]["definition"]["path"], "db.ts");
    assert_eq!(save["incomplete"], false);
    let write = path(&s, &["run", "--to-effect", "db.write"]);
    assert_eq!(write["status"], "found");
    assert_eq!(write["effect"]["site"]["via"], "db.insert");
    assert_eq!(write["effect"]["evidence"], "inferred");
    assert_eq!(write["chain"][2]["path"], "db.ts");
    let miss = path(&s, &["run", "--to-effect", "network"]);
    assert_eq!(miss["status"], "no_known_path");
    assert_eq!(miss["evidence"], "unknown");
    let report = s.get("explain", "run");
    assert_eq!(report["callees"].as_array().unwrap().len(), 2);
    assert_eq!(kinds(&report), ["db.write"]);
    assert_eq!(report["properties"]["purity"]["evidence"], "inferred");
    let cached = s.get("effects", "run");
    assert_eq!(cached["cached"], true);
    assert!(cached["effects"][0]["chain"][0].get("definition").is_none());
    s.write("db.ts", "export function save(){fetch('/api')}");
    assert_eq!(
        path(&s, &["run", "--to-effect", "network"])["status"],
        "found"
    );
}

#[test]
fn paths_report_ambiguity_cycles_unknowns_and_limits() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function work(){work(); plugin.save(); save(); foreign()}",
    );
    s.write(
        "b.ts",
        "function work(){save()} function save(){db.update()}",
    );
    s.write("c.ts", "function save(){db.insert()}");
    s.write("other.py", "def foreign():\n    pass\n");
    let ambiguous = path(&s, &["work", "save"]);
    assert_eq!(ambiguous["status"], "no_known_path");
    assert_eq!(
        ambiguous["boundaries"][0]["reason"],
        "ambiguous definitions"
    );
    assert_eq!(s.get("explain", "work")["status"], "unresolved");
    let scoped = path(&s, &["work", "save", "--from", "b.ts"]);
    assert_eq!(scoped["chain"][0]["definition"]["path"], "b.ts");
    let miss = path(&s, &["work", "save", "--from", "a.ts"]);
    assert_eq!(miss["status"], "no_known_path");
    assert_eq!(miss["incomplete"], true);
    assert_eq!(miss["truncated"], false);
    for reason in [
        "recursive spelling",
        "ambiguous definitions",
        "cross-language spelling",
        "qualified, dynamic or external call",
    ] {
        assert!(
            miss["boundaries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["reason"] == reason),
            "{miss}"
        );
    }
    let limited = path(
        &s,
        &[
            "work",
            "--from",
            "a.ts",
            "--to-effect",
            "cycle",
            "--limit",
            "1",
        ],
    );
    assert_eq!(limited["status"], "no_known_path");
    assert_eq!(limited["output_limited"], true);
    assert_eq!(limited["boundaries"].as_array().unwrap().len(), 1);
    s.write(
        "deep.ts",
        &(0..40)
            .map(|i| format!("function f{i}(){{f{}()}}\n", i + 1))
            .collect::<String>(),
    );
    let deep = path(&s, &["f0", "f36"]);
    assert_eq!(deep["status"], "no_known_path");
    assert_eq!(deep["truncated"], true);
    assert_eq!(deep["incomplete"], true);
}

#[test]
fn trace_cli_and_mcp_formats_and_validation() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function start(){end()} function end(){db.insert(1)}",
    );
    s.write("b.ts", "function start(){}");
    let cli = |args: &[&str]| {
        s.cmd()
            .arg("path")
            .arg(&s.root)
            .args(args)
            .output()
            .unwrap()
    };
    let text = String::from_utf8(cli(&["start", "end", "--from", "a.ts"]).stdout).unwrap();
    assert!(text.contains("inferred path to end") && text.contains("end a.ts:1:"));
    assert!(!cli(&["start", "end", "--to-effect", "db.write"])
        .status
        .success());
    assert!(!cli(&["start"]).status.success());
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for mut args in [
        json!({"op":"path","to_effect":"db.write"}),
        json!({"op":"path","target":"end","format":"text"}),
        json!({"op":"explain"}),
        json!({"op":"path","target":"end","to_effect":"db.write"}),
    ] {
        args["root"] = json!(s.root);
        args["name"] = json!("start");
        args["file"] = json!("a.ts");
        writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"astlynx","arguments":args}})).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let results: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].take())
        .collect();
    let content = |i: usize| results[i]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(content(0)).unwrap()["effect"]["kind"],
        "db.write"
    );
    assert_eq!(content(1), text.trim_end());
    assert_eq!(
        serde_json::from_str::<Value>(content(2)).unwrap()["source"]["path"],
        "a.ts"
    );
    assert_eq!(results[3]["isError"], true);
}

#[test]
fn effect_paths_include_contracts_package_sites_and_skipped_files() {
    let s = Sandbox::new();
    package(&s.root, "1", "export function run(){fetch('/api')}");
    s.write(
        "app.ts",
        "import {work} from '@demo/util'; function app(){work()}",
    );
    s.write(
        ".astlynx.json",
        r#"{"contracts":{"app":{"effects":["db.write"]}}}"#,
    );
    let contract = path(&s, &["app", "--to-effect", "db.write"]);
    assert_eq!(contract["effect"]["evidence"], "declared");
    assert_eq!(contract["effect"]["site"]["path"], "app.ts");
    assert_eq!(contract["chain"], json!([]));
    fs::write(s.root.join("skipped.ts"), [0xff]).unwrap();
    let network = path(&s, &["app", "--to-effect", "network"]);
    assert_eq!(network["effect"]["site"]["package"], "@demo/util");
    assert_eq!(network["effect"]["site"]["via"], "fetch");
    assert_eq!(network["incomplete"], true);
    assert_eq!(network["skipped"], json!(["skipped.ts"]));
}

impl Sandbox {
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(&self.root)
            .args([
                "-c",
                "user.name=Sample",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "snapshot"]);
    }
    fn changes(&self, op: &str, args: &[&str]) -> Value {
        let out = self
            .cmd()
            .arg(op)
            .arg(&self.root)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn symbol<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == name)
        .unwrap_or_else(|| panic!("{name} missing in {v}"))
}

#[test]
fn git_diff_marks_incomplete_effect_evidence_on_each_side() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write(
        "app.ts",
        "function save(){db.insert()} function load(){provider.load()}",
    );
    s.commit();
    s.write(
        "app.ts",
        "function save(){provider.save()} function load(){db.read()}",
    );
    let v = s.changes("diff", &[]);
    let save = symbol(&v, "save");
    assert_eq!(save["removed_effects"], json!(["db.write"]));
    assert_eq!(save["incomplete_effects"], json!(["after"]));
    let load = symbol(&v, "load");
    assert_eq!(load["added_effects"], json!(["db.read"]));
    assert_eq!(load["incomplete_effects"], json!(["before"]));
}

#[test]
fn git_diff_combines_commits_index_and_working_sources() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write(
        "app.ts",
        "function save(){db.read()}\nfunction same(){return 1}",
    );
    s.write("gone.ts", "function gone(){fetch('/old')}");
    s.write("api.ts", "function api(){save();gone()}");
    s.write("api.test.ts", "function integration(){api()}");
    s.write("test_other.py", "def test_other():\n    save()\n");
    s.write(".gitignore", "hidden.ts\n");
    s.commit();
    s.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    s.write("committed.ts", "function committed(){return 1}");
    s.commit();
    assert_eq!(s.changes("diff", &[])["files"], json!([]));
    s.git(&["rm", "gone.ts"]);
    s.write(
        "app.ts",
        "\nfunction save(){db.insert()}\nfunction same(){return 1}",
    );
    s.write("new file.ts", "function extra(){unknownCall()}");
    s.write("hidden.ts", "function hidden(){}");
    let output = s
        .cmd()
        .arg("effects")
        .arg(&s.root)
        .args(["--changed", "--limit", "1"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("effects against"));
    let index = fs::read(s.root.join(".git/index")).unwrap();
    let v = s.changes("diff", &["--base", "origin/main"]);
    assert_eq!(v["files"].as_array().unwrap().len(), 4, "{v}");
    assert_eq!(v["symbols"].as_array().unwrap().len(), 4, "{v}");
    assert_eq!(symbol(&v, "save")["added_calls"], json!(["db.insert"]));
    assert_eq!(symbol(&v, "save")["removed_calls"], json!(["db.read"]));
    assert_eq!(symbol(&v, "save")["added_effects"], json!(["db.write"]));
    assert_eq!(symbol(&v, "save")["removed_effects"], json!(["db.read"]));
    assert_eq!(symbol(&v, "gone")["removed_effects"], json!(["network"]));
    assert_eq!(symbol(&v, "committed")["status"], "added");
    assert!(!v["unknown"].as_array().unwrap().is_empty());
    assert_eq!(v["tests"][0]["path"], "api.test.ts");
    assert_eq!(v["tests"].as_array().unwrap().len(), 1);
    assert_eq!(v["truncated"], false);
    for (op, key) in [
        ("impact", "callers"),
        ("tests", "tests"),
        ("effects", "symbols"),
    ] {
        let focused = s.changes(op, &["--changed", "--base", "origin/main"]);
        assert_eq!(focused[key], v[key]);
    }
    assert_eq!(
        s.changes("review", &["--base", "origin/main"])["symbols"],
        v["symbols"]
    );
    assert_eq!(s.changes("diff", &["--limit", "1"])["truncated"], true);
    assert_eq!(fs::read(s.root.join(".git/index")).unwrap(), index);
    assert!(!s.root.join("gone.ts").exists());
    assert_eq!(kinds(&s.get("effects", "save")), ["db.write"]);
    assert_eq!(s.get("definitions", "gone")["items"], json!([]));
}

#[test]
fn git_diff_renames_history_and_filter_boundaries() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write("a.ts", "function legacy(){oldLeaf()}");
    s.write("b.ts", "function oldLeaf(){db.read()}");
    s.write("old.ts", "function unchanged(){return 1}");
    s.write("ui.ts", "function trigger(){legacy()}");
    s.write(".gitattributes", "*.ts filter=unsafe diff=unsafe\n");
    s.commit();
    s.git(&["mv", "a.ts", "moved.ts"]);
    fs::rename(s.root.join("old.ts"), s.root.join("new.ts")).unwrap();
    s.write("moved.ts", "function legacy(){fetch('/new')}");
    s.write("b.ts", "function oldLeaf(){db.insert()}");
    fs::remove_file(s.root.join("ui.ts")).unwrap();
    for key in [
        "filter.unsafe.clean",
        "diff.unsafe.textconv",
        "diff.external",
        "core.fsmonitor",
    ] {
        s.git(&["config", key, "touch unexpected"]);
    }
    let v = s.changes("diff", &[]);
    assert!(!s.root.join("unexpected").exists());
    let f = symbol(&v, "legacy");
    assert_eq!(f["status"], "renamed");
    assert_eq!(f["before"]["path"], "a.ts");
    assert_eq!(f["after"]["path"], "moved.ts");
    assert_eq!(f["removed_effects"], json!(["db.read"]));
    assert_eq!(f["added_effects"], json!(["network"]));
    assert_eq!(symbol(&v, "unchanged")["status"], "renamed");
    assert!(v["callers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["side"] == "before" && c["site"]["path"] == "ui.ts"));
    for base in ["--help", "HEAD:old.ts", "does-not-exist", "HEAD..HEAD", ""] {
        assert!(!s
            .cmd()
            .arg("diff")
            .arg(&s.root)
            .args(["--base", base])
            .output()
            .unwrap()
            .status
            .success());
    }
}

#[test]
fn git_diff_mcp_and_partial_sources() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write("a.ts", "function price(){return 1}");
    s.commit();
    s.write("a.ts", "function price(){return 2}");
    s.write("bad.ts", "function broken( {");
    s.write("big.ts", &" ".repeat(2 * 1024 * 1024 + 1));
    let mut mcp = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"id":1,"method":"tools/list"})).unwrap();
    writeln!(stdin,"{}",json!({"id":2,"method":"tools/call","params":{"name":"astlynx","arguments":{"op":"effects","changed":true,"base":"HEAD","root":s.root}}})).unwrap();
    drop(stdin);
    let out = mcp.wait_with_output().unwrap();
    let replies: Vec<Value> = std::str::from_utf8(&out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let schema = &replies[0]["result"]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(schema["changed"]["type"], "boolean");
    assert_eq!(schema["base"]["type"], "string");
    assert!(schema["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("diff")));
    let v: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(symbol(&v, "price")["status"], "modified");
    assert_eq!(v["skipped"], json!(["big.ts"]));
    assert!(v["unknown"].to_string().contains("partial extraction"));
}

#[test]
fn git_diff_keeps_existing_tests_for_deleted_imports() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    s.write("lib.ts", "export function removed(){db.read()}");
    s.write(
        "lib.spec.ts",
        "import {removed} from './lib'; function check(){removed()}",
    );
    s.write("gone.test.ts", "function checkGone(){removed()}");
    s.commit();
    s.git(&["rm", "lib.ts", "gone.test.ts"]);
    let v = s.changes("tests", &["--changed"]);
    assert_eq!(
        v["tests"],
        json!([{"path":"lib.spec.ts","owner":"check"}]),
        "{v}"
    );
}

#[test]
fn batch_is_bounded_and_isolates_invalid_operations() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "function target() { db.insert(42) }\nfunction caller() { target() }",
    );
    let queries = json!([
        {"op":"symbols","limit":1}, {"op":"clean"}, {"op":"apply","token":"ignored"},
        {"op":"batch"}, {"op":"rename"}, {"op":"lsp"}, {"op":"index"},
        {"op":"symbols","root":s.root}, {"op":"definitions"}, {"op":"symbols","limit":501},
        {"op":"effects","name":"caller","file":"a.ts"}, {"op":"callers","name":"target"}
    ]);
    let v = s.get("batch", &queries.to_string());
    assert_eq!(v["refresh"], "scan");
    assert_eq!(v["generation"], s.get("verify", "")["generation"]);
    assert!(v["timings_us"]["scan"].is_number());
    let rows = v["results"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0]["result"]["truncated"], true);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["index"], i);
        assert!(row["timings_us"]["row_sql"].is_number());
        assert!(row["timings_us"]["resolution"].is_number());
        assert_eq!(row["error"].is_string(), (1..10).contains(&i));
    }
    assert_eq!(kinds(&rows[10]["result"]), ["db.write"]);
    assert_eq!(rows[11]["result"], s.get("callers", "target"));
    let too_large = json!({"root":s.root, "op":"batch", "queries":[{"op":"symbols","name":"a".repeat(128 * 1024)}]});
    let err = Ledger::new(s.dir.path().to_owned())
        .query(&too_large)
        .unwrap_err();
    assert!(err.to_string().contains("128 KiB"));
    for input in [
        json!([]),
        json!({}),
        json!(vec![json!({"op":"symbols"}); 33]),
    ] {
        let out = s
            .cmd()
            .arg("batch")
            .arg(&s.root)
            .arg(input.to_string())
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("queries"));
    }
}

#[test]
fn batch_stdin_and_mcp_share_the_same_generation() {
    let s = Sandbox::new();
    s.write("a.py", "def target(): return 42");
    let input = json!([{"op":"definitions","name":"target"}]);
    let pipe = |args: &[&str], data: &str| {
        let mut child = s
            .cmd()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{data}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let cli: Value = serde_json::from_str(&pipe(
        &["batch", s.root.to_str().unwrap(), "-"],
        &input.to_string(),
    ))
    .unwrap();
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"astlynx",
        "arguments":{"root":s.root,"op":"batch","queries":input,"watch":true}}});
    let out = pipe(
        &["mcp"],
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}
{request}"#
        ),
    );
    let mut replies = out
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let list = replies.next().unwrap();
    let schema = &list["result"]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(schema["queries"]["maxItems"], 32);
    assert!(schema["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("batch")));
    let response = replies.next().unwrap();
    let mcp: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cli["generation"], mcp["generation"]);
    assert_eq!(cli["results"][0]["result"], mcp["results"][0]["result"]);
}

#[test]
fn batch_observes_edits_replacements_creates_and_deletes() {
    let s = Sandbox::new();
    let query = r#"[{"op":"symbols"},{"op":"definitions","name":"new"}]"#;
    let check = |names: &[&str]| {
        let v = s.get("batch", query);
        let items = v["results"][0]["result"]["items"].as_array().unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            names
        );
        assert_eq!(
            v["results"][1]["result"]["items"].as_array().unwrap().len(),
            usize::from(names.contains(&"new"))
        );
        v["generation"].clone()
    };
    s.write("a.ts", "function old() {}");
    let first = check(&["old"]);
    s.write("a.ts", "function new() {}");
    assert_ne!(first, check(&["new"]));
    s.write("temp", "function alt() {}");
    fs::rename(s.root.join("temp"), s.root.join("a.ts")).unwrap();
    let replaced = check(&["alt"]);
    s.write("b.ts", "function new() {}");
    check(&["alt", "new"]);
    fs::remove_file(s.root.join("b.ts")).unwrap();
    assert_eq!(replaced, check(&["alt"]));
    assert_eq!(replaced, s.get("verify", "")["generation"]);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn watched_queries_reconcile_and_never_relax_default_reads() {
    use std::time::{Duration, Instant};
    let s = Sandbox::new();
    let watched = || {
        let out = s
            .cmd()
            .arg("symbols")
            .arg(&s.root)
            .args(["--watch", "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let await_hit = |name: &str| {
        let start = Instant::now();
        loop {
            let v = watched();
            let found = v["items"][0]["name"].as_str().unwrap_or("");
            if v["refresh"] == "watch-hit" && found == name {
                return v["generation"].clone();
            }
            assert!(start.elapsed() < Duration::from_secs(4), "{v}");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    s.write("a.ts", "function old() {}");
    s.get("index", "");
    let first = await_hit("old");
    s.write("a.ts", "function new() {}");
    assert_ne!(first, await_hit("new"));
    s.write("temp", "function alt() {}");
    fs::rename(s.root.join("temp"), s.root.join("a.ts")).unwrap();
    let replaced = await_hit("alt");
    fs::remove_file(s.root.join("a.ts")).unwrap();
    await_hit("");
    s.write("b.ts", "function alt() {}");
    assert_ne!(replaced, await_hit("alt"));
    s.write("b.ts", "function end() {}");
    assert_eq!(s.get("symbols", "")["items"][0]["name"], "end");
    assert_eq!(watched()["generation"], s.get("verify", "")["generation"]);
    s.get("clean", "");
    assert_eq!(watched()["refresh"], "watch-scan");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn watched_batches_keep_aliases_with_the_matching_generation() {
    let s = Sandbox::new();
    s.write("read.ts", "export function save(){db.read()}");
    s.write("write.ts", "export function save(){db.insert(1)}");
    s.write(
        "client.ts",
        "import {save} from '@store'; function submit(){save()}",
    );
    let requests =
        r#"[{"op":"effects","name":"submit","file":"client.ts"},{"op":"callers","name":"save"}]"#;
    let mut previous = Value::Null;
    for (name, kind) in [("read", "db.read"), ("write", "db.write")] {
        s.write(
            "tsconfig.json",
            &json!({"compilerOptions":{"paths":{"@store":[name]}}}).to_string(),
        );
        let fresh = s.get("batch", requests);
        assert_ne!(fresh["generation"], previous);
        previous = fresh["generation"].clone();
        for _ in 0..2 {
            let v = s.query_with(&s.root, "batch", requests, &["--watch"]);
            assert_eq!(v["generation"], previous);
            assert_eq!(kinds(&v["results"][0]["result"]), [kind], "{v}");
            assert_eq!(v["results"][1]["result"]["items"][0]["path"], "client.ts");
        }
    }
}

#[path = "cases/handles.rs"]
mod handles;
#[path = "cases/token_budget.rs"]
mod token_budget;
