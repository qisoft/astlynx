//! One test per guarantee of the inspect card. Each checks both sides of a
//! difference, because a missing fact must never look like a safe one.
use super::edit::mcp;
use super::*;

pub(super) fn inspect(s: &Sandbox, name: &str, flags: &[&str]) -> Value {
    s.query_with(&s.root, "inspect", name, flags)
}

fn rows<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v[key]["items"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn kind<'v>(v: &'v Value, name: &str) -> &'v Value {
    v["effect_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == name)
        .unwrap_or(&Value::Null)
}

fn input<'v>(v: &'v Value, name: &str) -> &'v Value {
    rows(v, "inputs")
        .iter()
        .find(|k| k["name"] == name)
        .unwrap_or(&Value::Null)
}

/// Inspect `run` in a project with one file.
fn run(source: &str, flags: &[&str]) -> Value {
    let s = Sandbox::new();
    s.write("a.ts", source);
    inspect(&s, "run", flags)
}

const SEND: &str = "function send(){ bus.emit('x') }\n";

#[test]
fn both_call_paths_of_a_repeated_callee_survive_in_any_order() {
    for body in ["if(a){ send() } send()", "send(); if(a){ send() }"] {
        let source = format!("{SEND}export function run(a: boolean){{ {body} }}");
        let v = run(&source, &["--intent", "retry"]);
        let sends: Vec<_> = rows(&v, "sequence")
            .iter()
            .filter(|r| r["kind"] == "event")
            .collect();
        assert_eq!(sends.len(), 2, "{v}");
        assert_eq!(
            sends.iter().filter(|r| r["condition"] == "a").count(),
            1,
            "{v}"
        );
        let event = kind(&v, "event");
        assert_eq!(
            (&event["at_least"], &event["at_most"]),
            (&json!(1), &json!(2))
        );
        // The plain effect query keeps both paths too.
        let s = Sandbox::new();
        s.write("a.ts", &source);
        let events = s.get("effects", "run")["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "event")
            .count();
        assert_eq!(events, 2);
    }
    // Two branches of one decision send once.
    let v = run(
        &format!("{SEND}export function run(a: boolean){{ if(a){{ send() }} else {{ send() }} }}"),
        &["--intent", "retry"],
    );
    let event = kind(&v, "event");
    assert_eq!(
        (&event["at_least"], &event["at_most"]),
        (&json!(1), &json!(1))
    );
}

#[test]
fn repeated_paths_never_hide_a_later_kind() {
    let s = Sandbox::new();
    let calls = "leaf();".repeat(200);
    s.write(
        "a.ts",
        &format!("function leaf(){{ bus.emit(1) }} function last(){{ db.insert(1) }} export function run(){{ {calls} last() }}"),
    );
    let v = s.get("effects", "run");
    assert!(kinds(&v).contains(&"db.write"), "{v}");
    assert_eq!(v["truncated"], false);
}

#[test]
fn a_transitive_write_is_visible_at_limit_one() {
    let mutations: String = (0..20).map(|i| format!("this.a{i} = {i};")).collect();
    let s = Sandbox::new();
    s.write(
        "a.ts",
        &format!("function store(){{ db.insert(1) }}\nexport class C {{ run(){{ {mutations} store() }} }}"),
    );
    let v = inspect(&s, "C.run", &["--limit", "1", "--select", "effects"]);
    assert_eq!(rows(&v, "effects").len(), 1);
    assert_eq!(v["output_limited"], true);
    assert_eq!(kind(&v, "db.write")["at_least"], 1, "{v}");
    let text = report(&s, "inspect", &["C.run", "--limit", "1"]);
    assert!(text.contains("db.write"), "{text}");
    // Leaving a section out is not the same as finding nothing.
    let v = inspect(&s, "C.run", &["--select", "signature"]);
    assert!(v.get("effect_kinds").is_none());
    assert_eq!(v["coverage"]["effects"], "not checked");
    let text = report(&s, "inspect", &["C.run", "--select", "signature"]);
    assert!(text.contains("not checked: effects"), "{text}");
    assert!(!text.contains("effects: none"), "{text}");
}

#[test]
fn same_name_methods_are_separate_and_handles_keep_the_position() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export class A {\n  save(){ db.insert(1) }\n}\nexport class B {\n  save(){ bus.emit(1) }\n}\n",
    );
    let v = inspect(&s, "save", &[]);
    assert_eq!(v["status"], "ambiguous");
    let owners: Vec<_> = rows(&v, "candidates").iter().map(|r| &r["owner"]).collect();
    assert_eq!(owners, ["A", "B"]);
    for (flags, effect, other) in [
        (vec!["--owner", "A"], "db.write", "event"),
        (vec!["--owner", "B"], "event", "db.write"),
        (vec!["--from", "a.ts", "--line", "5"], "event", "db.write"),
        (
            vec!["--from", "a.ts", "--line", "2", "--column", "3"],
            "db.write",
            "event",
        ),
    ] {
        let flags = [&flags[..], &["--save-result", "--select", "effects"]].concat();
        let v = inspect(&s, "save", &flags);
        assert_eq!(v["status"], "resolved", "{v}");
        assert!(
            !kind(&v, effect).is_null() && kind(&v, other).is_null(),
            "{v}"
        );
        let next = mcp(
            &s,
            json!({"op":"inspect","handle":v["handle"],"intent":"retry"}),
            false,
        );
        assert_eq!(next["location"], v["location"]);
        assert!(kind(&next, other).is_null(), "{next}");
    }
    assert_eq!(inspect(&s, "B.save", &[])["location"]["line"], 5);
}

#[test]
fn a_handler_passed_as_a_value_is_a_use() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export function onPay(id: string){ db.insert(id) }\n",
    );
    s.write(
        "b.ts",
        "import { onPay as handler } from './a'\nexport const routes = { pay: handler }\nexport const list = [handler]\n",
    );
    s.write("c.ts", "function onPay(){}\nonPay()\n");
    let v = inspect(&s, "onPay", &["--from", "a.ts", "--intent", "refactor"]);
    let uses = rows(&v, "uses");
    let lines: Vec<_> = uses
        .iter()
        .filter(|u| u["access"] != "import")
        .map(|u| (u["path"].as_str().unwrap(), u["line"].as_u64().unwrap()))
        .collect();
    assert_eq!(lines, [("b.ts", 2), ("b.ts", 3)], "{v}");
}

#[test]
fn hidden_inputs_name_their_writers() {
    let class = |body: &str| {
        run(
            &format!("export class P {{ private rate = 1.2; {body} run(n: number){{ return n * this.rate }} }}"),
            &["--intent", "cache"],
        )
    };
    let stable = class("");
    let changing = class("adjust(x: number){ this.rate = x }");
    let row = input(&changing, "this.rate");
    assert_eq!(row["stable"], "no", "{changing}");
    assert_eq!(row["writers"][0]["owner"], "adjust");
    assert_ne!(input(&stable, "this.rate")["stable"], "no", "{stable}");
    assert!(input(&stable, "this.rate")["writers"]
        .as_array()
        .is_none_or(|w| w.is_empty()));
    // The environment is an input as well.
    let v = run(
        "export function run(){ return process.env.MODE }",
        &["--intent", "cache"],
    );
    assert!(rows(&v, "inputs")
        .iter()
        .any(|r| r["name"].as_str().unwrap().starts_with("process.env")));
}

#[test]
fn collection_calls_and_delete_are_writes() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "const seen = new Map<string, number>()
export function put(k: string){ seen.set(k, 1) }
export function drop(k: string){ seen.delete(k) }
export function look(k: string){ return seen.get(k) }
export function odd(){ (seen as any).compact() }
export class C { value?: number; clear(){ delete this.value } read(){ return this.value } }
",
    );
    let v = inspect(&s, "seen", &["--select", "reads,writes"]);
    let owners = |key: &str| -> Vec<&str> {
        rows(&v, key)
            .iter()
            .map(|r| r["owner"].as_str().unwrap())
            .collect()
    };
    let writes = owners("writes");
    for owner in ["put", "drop", "odd"] {
        assert!(writes.contains(&owner), "{owner} {v}");
    }
    assert!(!writes.contains(&"look"));
    assert!(owners("reads").contains(&"look"));
    let v = inspect(&s, "value", &["--select", "writes", "--limit", "1"]);
    assert_eq!(rows(&v, "writes")[0]["access"], "delete", "{v}");
    let v = inspect(&s, "C.clear", &["--select", "effects"]);
    assert!(!kind(&v, "mutation.delete").is_null(), "{v}");
    assert!(kinds(&s.get("effects", "clear")).contains(&"mutation.delete"));
}

#[test]
fn arguments_decide_which_callee_branch_runs() {
    let clock = "function time(now = Date.now()){ return now }\n";
    let read = |body: &str| {
        run(
            &format!("{clock}export function run(){{ return {body} }}"),
            &["--intent", "cache"],
        )
    };
    assert!(kind(&read("time(0)"), "time").is_null());
    assert_eq!(kind(&read("time()"), "time")["at_least"], 1);
    assert!(!kind(&read("time(undefined)"), "time").is_null());

    let store = "function write(dry: boolean){ if(dry) return; db.insert(1) }\n";
    let call = |arg: &str| {
        run(
            &format!("{store}export function run(flag: boolean){{ write({arg}) }}"),
            &["--intent", "retry"],
        )
    };
    assert!(kind(&call("true"), "db.write").is_null());
    assert_eq!(kind(&call("false"), "db.write")["at_least"], 1);
    let open = call("flag");
    let write = kind(&open, "db.write");
    assert_eq!(
        (&write["at_least"], &write["at_most"]),
        (&json!(0), &json!(1))
    );

    let push = "function add(list: number[]){ list.push(1) }\n";
    let resources = |body: &str| -> Vec<String> {
        let v = run(
            &format!("{push}export function run(a: number[], b: number[]){{ {body} }}"),
            &["--intent", "parallelize"],
        );
        rows(&v, "sequence")
            .iter()
            .filter(|r| r["kind"] == "mutation.array")
            .map(|r| r["resource"].to_string())
            .collect()
    };
    let shared = resources("add(a); add(a)");
    let apart = resources("add(a); add(b)");
    assert_eq!((shared.len(), apart.len()), (2, 2));
    assert_eq!(shared[0], shared[1]);
    assert_ne!(apart[0], apart[1]);
}

#[test]
fn failure_after_a_write_differs_from_failure_before_it() {
    let flow = |body: &str| {
        run(
            &format!("export async function run(o: any){{ {body} }}"),
            &["--intent", "retry"],
        )
    };
    let after = flow("await db.insert(o); if(!o.ok) throw new Error('late')");
    let before = flow("if(!o.ok) throw new Error('early'); await db.insert(o)");
    let left = |v: &Value| -> usize {
        rows(v, "after_failure")
            .iter()
            .map(|f| f["after"].as_array().unwrap().len())
            .sum()
    };
    assert!(left(&after) > 0, "{after}");
    let steps = rows(&before, "sequence");
    let error = steps.iter().find(|r| r["kind"] == "error").unwrap();
    assert!(
        rows(&before, "after_failure")
            .iter()
            .all(|f| f["step"] != error["step"]),
        "{before}"
    );
    // Protection is unknown unless something in the code supports it.
    assert_ne!(after["properties"]["idempotence"]["evidence"], "proven");
    let v = run(
        "let n = 0\nexport async function run(){ const old = n; await fetch('/x'); n = old + 1 }",
        &["--intent", "parallelize"],
    );
    assert!(
        !v["state_across_await"].as_array().unwrap().is_empty(),
        "{v}"
    );
}

#[test]
fn models_follow_the_import_and_not_the_method_name() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "import http from 'axios'\nexport function send(){ return http.post('/x') }\n",
    );
    s.write(
        "b.ts",
        "const http = { post(x: string){ return x } }\nexport function local(){ return http.post('/x') }\n",
    );
    let v = inspect(&s, "send", &["--intent", "retry"]);
    assert!(!kind(&v, "network").is_null(), "{v}");
    let v = inspect(&s, "local", &["--intent", "retry"]);
    assert!(kind(&v, "network").is_null(), "{v}");
    assert_eq!(v["unknown_count"], 0, "{v}");
}

#[test]
fn competing_implementations_stay_visible() {
    let v = run(
        "interface Sink { put(x: number): void }
class Disk implements Sink { put(x: number){ fs.writeFileSync('x', x) } }
class Memory implements Sink { put(x: number){} }
export function run(sink: Sink){ sink.put(1) }",
        &["--intent", "retry"],
    );
    let text = v["implementations"].to_string();
    assert!(
        text.contains("\"line\":2") && text.contains("\"line\":3"),
        "{v}"
    );
    assert_eq!(kind(&v, "fs.write")["at_least"], 0, "{v}");
    assert_eq!(v["incomplete"], true);
}

#[test]
fn a_language_server_settles_one_open_call() {
    const SERVER: &str = r#"
import json, sys, pathlib
stream = sys.stdin.buffer
while True:
    length = 0
    for header in stream:
        if header.lower().startswith(b'content-length:'):
            length = int(header.split(b':')[1])
        if not header.strip():
            break
    if not length:
        break
    msg = json.loads(stream.read(length))
    if 'id' not in msg:
        continue
    result = None
    if msg['method'] == 'initialize':
        result = {'capabilities': {'definitionProvider': True}}
    if msg['method'] == 'textDocument/definition':
        spot = {'line': 0, 'character': 24}
        result = [{'uri': pathlib.Path('impl.ts').resolve().as_uri(), 'range': {'start': spot, 'end': spot}}]
    data = json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result})
    print('Content-Length: %d\r\n\r\n%s' % (len(data), data), end='', flush=True)
"#;
    let s = Sandbox::new();
    let home = s.dir.path().join("state");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    fs::write(
        home.join("providers.json"),
        json!([{"language":"typescript","command":"python3","args":["-c",SERVER]}]).to_string(),
    )
    .unwrap();
    s.write(
        "impl.ts",
        "export const impl = {   put(){ db.insert(1) } }\n",
    );
    s.write(
        "a.ts",
        "declare const box: any\nexport function run(){ box.put() }\n",
    );
    let open = inspect(&s, "run", &["--intent", "retry"]);
    assert_eq!(open["incomplete"], true);
    assert!(kind(&open, "db.write").is_null());
    let v = mcp(
        &s,
        json!({"op":"inspect","name":"run","intent":"retry","verify_lsp":true,"provider":"python3"}),
        false,
    );
    assert_eq!(
        v["verification"]["definition"]["path"], "impl.ts",
        "{}",
        v["verification"]
    );
    assert_eq!(kind(&v, "db.write")["at_least"], 1, "{v}");
    let v = mcp(
        &s,
        json!({"op":"inspect","name":"run","verify_lsp":true,"provider":"no-such-provider"}),
        false,
    );
    assert_eq!(v["verification"]["status"], "unavailable", "{v}");
    assert_eq!(v["incomplete"], true);
}

#[test]
fn inspect_batches_are_bounded() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export function one(){ db.insert(1) }\nexport function two(){ return 2 }\n",
    );
    let queries: Vec<_> = ["one", "two"]
        .iter()
        .map(|n| json!({"op":"inspect","name":n}))
        .collect();
    let v = mcp(&s, json!({"op":"batch","queries":queries}), false);
    let text = v.to_string();
    assert!(text.contains("db.write") && text.contains("two"), "{v}");
    let many = vec![json!({"op":"inspect","name":"one"}); 9];
    mcp(&s, json!({"op":"batch","queries":many}), true);
}

#[test]
fn a_saved_card_is_compared_with_the_edited_source() {
    let s = Sandbox::new();
    s.write("rate.ts", "export let rate = 1\n");
    s.write(
        "a.ts",
        "import { rate } from './rate'\nexport function price(n: number){ return n * rate }\n",
    );
    s.write(
        "a.test.ts",
        "import { price } from './a'\nit('works', () => { price(1) })\n",
    );
    let id = inspect(&s, "price", &["--save-result"])["handle"].clone();
    let compare = || mcp(&s, json!({"op":"inspect","compare":id}), false);
    let same = compare();
    assert_eq!(same["changed"], json!({}), "{same}");
    // A dependency starts to change while the function stays the same.
    s.write(
        "rate.ts",
        "export let rate = 1\nexport function raise(){ rate++ }\n",
    );
    let v = compare();
    assert_eq!(v["changed_dependencies"], json!(["rate.ts"]), "{v}");
    assert!(v["changed"]["inputs"].to_string().contains("no"), "{v}");
    // The declaration moved and gained a write.
    s.write(
        "a.ts",
        "import { rate } from './rate'\n\nexport function price(n: number){ db.insert(n); return n * rate }\n",
    );
    let v = compare();
    assert_eq!(v["rebinding"]["moved"], true);
    assert!(v["changed"]["effects"]["added"]
        .to_string()
        .contains("db.write"));
    assert!(v["tests"].to_string().contains("a.test.ts"), "{v}");
    // The old card must not serve as a target any more.
    mcp(&s, json!({"op":"inspect","handle":id}), true);
    s.write(
        "a.ts",
        "export function price(){}\nexport class X {}\nexport function price(){ }\n",
    );
    let v = compare();
    assert_eq!(v["rebinding"]["status"], "ambiguous", "{v}");
    assert_eq!(v["status"], "unbound");
    s.write("a.ts", "export function cost(){}\n");
    assert_eq!(compare()["rebinding"]["status"], "missing");
}

#[test]
fn a_block_function_shadows_a_callback_parameter() {
    let shadowed = "function run(save: () => void){ { save(); function save(){ db.insert(1) } } }";
    let s = Sandbox::new();
    s.write("a.ts", shadowed);
    let v = s.get("effects", "run");
    assert!(kinds(&v).contains(&"db.write"), "{v}");
    let v = s.get("callers", "save");
    assert_eq!(v["items"][0]["owner"], "run@1:10", "{v}");
    assert_eq!(kind(&inspect(&s, "run", &[]), "db.write")["at_least"], 1);
    // Outside the block the parameter is called.
    let v = run(
        "function run(save: () => void){ save(); { function save(){ db.insert(1) } } }",
        &["--intent", "retry"],
    );
    assert!(kind(&v, "db.write").is_null(), "{v}");
    assert_eq!(v["incomplete"], true);
}

#[test]
fn diff_reports_added_and_removed_callback_calls() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    let (without, with) = (
        "function run(cb: () => void){ }\n",
        "function run(cb: () => void){ cb() }\n",
    );
    for (old, new, key, other) in [
        (without, with, "added_calls", "removed_calls"),
        (with, without, "removed_calls", "added_calls"),
    ] {
        s.write("a.ts", old);
        s.git(&["add", "."]);
        s.git(&["commit", "--allow-empty", "-qm", "x"]);
        s.write("a.ts", new);
        let v = s.changes("diff", &[]);
        let run = v["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == "run")
            .unwrap();
        assert_eq!(run[key], json!(["cb"]), "{v}");
        assert_eq!(run[other], json!([]));
    }
}

#[test]
fn a_card_with_many_failures_can_be_saved_and_compared() {
    let s = Sandbox::new();
    let code = |count: usize, last: &str| {
        let all: Vec<_> = (0..count)
            .map(|i| format!("  db.insert('a rather long name of a table', {i})\n"))
            .collect();
        format!("export function run(){{\n{}{last}}}\n", all.concat())
    };
    s.write("a.ts", &code(100, ""));
    let id = inspect(&s, "run", &["--save-result"])["handle"].clone();
    assert!(id.is_string(), "{id}");
    let compare = || mcp(&s, json!({"op":"inspect","compare":id}), false);
    assert_eq!(compare()["changed"], json!({}));
    // A small card is still compared with the large one fact by fact.
    s.write("a.ts", &code(3, ""));
    let v = compare();
    assert_eq!(v["changed"]["sequence"]["removed_count"], 97, "{v}");
    assert_eq!(v["changed"]["sequence"]["added_count"], 0, "{v}");
    s.write("a.ts", &code(100, "  bus.emit(1)\n"));
    let v = compare();
    assert_eq!(v["changed"]["sequence"]["added_count"], 1, "{v}");
    assert_eq!(v["changed"]["after_failure"], Value::Null, "{v}");
}
