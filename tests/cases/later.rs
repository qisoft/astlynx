//! Calls that overlap, failures between effects and state that outlives a call.
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a call of a list has not finished when the next one starts",
        "db.write",
        MAYBE,
        "export async function run(){ const o: any = {}; const a = async () => { await 0; o.ready = true }; const b = async () => { if (!o.ready) db.insert(1) }; await Promise.all([a(), b()]) }",
    ),
    case(
        "and goes on after the next one has started",
        "db.write",
        MAYBE,
        "export async function run(){ const o: any = {}; const a = async () => { await 0; if (o.ready) db.insert(1) }; const b = async () => { o.ready = true }; await Promise.all([a(), b()]) }",
    ),
    case(
        "a call that nobody awaits is not done",
        "db.write",
        MAYBE,
        "export async function run(){ const o: any = {}; const a = async () => { await 0; o.ready = true }; a(); if (!o.ready) db.insert(1) }",
    ),
    case(
        "and sees what the caller changes",
        "db.write",
        MAYBE,
        "export async function run(){ const o: any = {}; const a = async () => { await 0; if (o.ready) db.insert(1) }; a(); o.ready = true }",
    ),
    case(
        "so does the callback of a promise",
        "db.write",
        MAYBE,
        "export function run(p){ const o: any = {}; p.then(() => { if (o.ready) db.insert(1) }); o.ready = true }",
    ),
    case(
        "an awaited call is done",
        "db.write",
        None,
        "export async function run(){ const o: any = {}; const a = async () => { await 0; o.ready = true }; await a(); if (!o.ready) db.insert(1) }",
    ),
    case(
        "a list that contains itself",
        "db.write",
        ONE,
        "function make(){ const a: any[] = []; a.push(a); return a }\nexport function run(){ make(); make(); db.insert(1) }",
    ),
    case(
        "two calls make two lists",
        "db.write",
        ONE,
        "function make(): any[] { return [] }\nexport function run(){ const a = make(), b = make(); a.push(1); if (b.reduce(() => false, true)) db.insert(1) }",
    ),
    case(
        "a method that the instance replaces",
        "db.write",
        MAYBE,
        "class C { save(){} }\nexport function run(){ const c = new C(); c.save = () => db.insert(1); c.save() }",
    ),
    case(
        "and one that its constructor replaces",
        "db.write",
        MAYBE,
        "class C { constructor(){ this.save = () => db.insert(1) } save(){} }\nfunction make(){ return new C() }\nexport function run(){ make().save() }",
    ),
    case(
        "a handler behind the reply of a client",
        "db.write",
        ONE,
        "import axios from 'axios'\nexport async function run(){ await axios.get('/x').then(() => db.insert(1)) }",
    ),
    case(
        "the second handler does not take a throw of the first",
        "db.write",
        None,
        "export async function run(){ await Promise.resolve(1).then(() => { throw Error() }, () => 0); db.insert(1) }",
    ),
    case(
        "a fulfilled promise skips the handler of a rejection",
        "db.write",
        None,
        "export async function run(){ await Promise.resolve(1).catch(() => { db.insert(1) }) }",
    ),
    case(
        "a race of rejected promises",
        "db.write",
        None,
        "export async function run(){ await Promise.race([Promise.reject(1)]); db.insert(1) }",
    ),
    case(
        "any of rejected promises",
        "db.write",
        None,
        "export async function run(){ await Promise.any([Promise.reject(1)]); db.insert(1) }",
    ),
    case(
        "any of nothing",
        "db.write",
        None,
        "export async function run(){ await Promise.any([]); db.insert(1) }",
    ),
    case(
        "any with one that can fulfill",
        "db.write",
        ONE,
        "export async function run(p){ await Promise.any([Promise.reject(1), p]); db.insert(1) }",
    ),
    case(
        "a read that can fail before the effect",
        "db.write",
        MAYBE,
        "export function run(o){ try { o.x; db.insert(1) } catch {} }",
    ),
    case(
        "a failing read in a callee",
        "db.write",
        MAYBE,
        "function name(o){ return o.name }\nexport function run(o){ try { name(o); db.insert(1) } catch {} }",
    ),
    case(
        "a text that may not parse",
        "db.write",
        MAYBE,
        "export function run(text: string){ try { JSON.parse(text); db.insert(1) } catch {} }",
    ),
    case(
        "a typed value can be read",
        "db.write",
        ONE,
        "interface Order { id: string }\nexport function run(o: Order){ try { db.insert(o.id) } catch {} }",
    ),
    case(
        "every alternative throws",
        "db.write",
        None,
        "function a(){ throw Error('a') }\nfunction b(){ throw Error('b') }\nexport function run(flag){ const f = flag ? a : b; f(); db.insert(1) }",
    ),
    case(
        "one alternative throws",
        "db.write",
        ONE,
        "function a(){ throw Error('a') }\nfunction b(){}\nexport function run(flag){ const f = flag ? a : b; f(); db.insert(1) }",
    ),
    case(
        "the receiver that forEach is given",
        "db.write",
        ANY,
        "export function run(){ const o = {on: false, f(){ if (this.on) db.insert(1) }}; [1].forEach(o.f, {on: true}) }",
    ),
    case(
        "a getter of a nested object that is serialized",
        "db.write",
        ONE,
        "export function run(){ return JSON.stringify({child: {get x(){ db.insert(1); return 1 }}}) }",
    ),
    case(
        "toJSON replaces the object",
        "db.write",
        None,
        "export function run(){ return JSON.stringify({get x(){ db.insert(1); return 1 }, toJSON(){ return 1 }}) }",
    ),
    case(
        "an object that contains itself",
        "db.write",
        ONE,
        "export function run(){ const o: any = {get x(){ db.insert(1); return 1 }}; o.self = o; try { JSON.stringify(o) } catch {} }",
    ),
    case(
        "a map inside of an object of the module",
        "mutation.collection",
        ONE,
        "const shared = {cache: new Map()}\nexport function run(){ shared.cache.set('k', 1) }",
    ),
    case(
        "an instance inside of an object of the module",
        "mutation.assign",
        ONE,
        "class Store { last = 0 }\nconst shared = {store: new Store()}\nexport function run(){ shared.store.last = 1 }",
    ),
    case(
        "one of two objects",
        "db.write",
        MAYBE,
        "class A { m(){} }\nclass B { m(){ db.insert(1) } }\nexport function run(c){ const x = c ? new A() : new B(); x.m() }",
    ),
    case(
        "both objects do it",
        "db.write",
        ONE,
        "class A { m(){ db.insert(1) } }\nclass B { m(){ db.insert(2) } }\nfunction make(c){ if (c) return new A(); return new B() }\nexport function run(c){ make(c).m() }",
    ),
    case(
        "a client or a double",
        "network",
        MAYBE,
        "import axios from 'axios'\nclass Fake { get(){} }\nexport function run(c){ (c ? new Fake() : axios).get('/x') }",
    ),
    case(
        "an executor that can fail before the effect",
        "db.write",
        MAYBE,
        "export function run(o){ const p = new Promise(ok => { o.x; db.insert(1); ok(1) }) }",
    ),
    case(
        "a computed name in an earlier round",
        "db.write",
        ANY,
        "export function run(xs){ const o: any = {}; for (const x of xs) { if (o.on) db.insert(1); else o[`on`] = true } }",
    ),
    case(
        "a write to a frozen object throws",
        "db.write",
        MAYBE,
        "export function run(){ const o = Object.freeze({x: 1}); try { o.x = 2; db.insert(1) } catch {} }",
    ),
];

#[test]
fn overlapping_calls_and_shared_state() {
    check(CASES);
}

#[test]
fn a_key_depends_on_what_was_put_into_its_parts() {
    let repeat = |body: &str| {
        let (v, _) = steps(
            &format!("let count = 0\nclass Id {{ value: any = Math.random() }}\nexport async function run(id: string){{ {body}; await fetch('/x', {{ method: 'POST', headers: {{ 'idempotency-key': k }} }}) }}"),
            "retry",
        );
        v["protection"]["idempotency_keys"][0]["repeat"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for body in [
        "const parts: any[] = []; parts.push(Math.random()); const k = parts.join('-')",
        "const o: any = {}; o.a = Math.random(); const k = JSON.stringify(o)",
        "const o: any = {a: {}}; o.a.b = Math.random(); const k = JSON.stringify(o)",
        "const k = `${++count}-${id}`",
        "const o: any = {b: Math.random()}; const k = JSON.stringify(Object.assign({}, o))",
        "const k = new Id().value",
    ] {
        assert!(repeat(body).contains("can send another"), "{body}");
    }
    let known = "const parts: any[] = []; parts.push(id); const k = parts.join('-')";
    assert!(repeat(known).contains("for equal arguments"));
    let changed = "const parts: any[] = [id]; fill(parts); const k = parts.join('-')";
    assert!(repeat(changed).contains("unknown"));
}

#[test]
fn long_names_are_not_copied_for_every_use() {
    let name = "x".repeat(200_000);
    let args = "x, ".repeat(20_000);
    let (v, _) = steps(
        &format!(
            "function use(...all){{}}\nexport function run(o){{ const x = o.{name}; use({args}) }}"
        ),
        "retry",
    );
    assert_eq!(v["status"], "resolved", "{v}");
}

#[test]
fn dropped_facts_are_reported() {
    let names = |f: &dyn Fn(usize) -> String| (0..70).map(f).collect::<String>();
    let s = Sandbox::new();
    let source = format!(
        "{}let last = 1\nexport function set(){{ last = 2 }}\nexport function run(){{ return [{} last] }}\n",
        names(&|i| format!("let v{i} = {i}\n")),
        names(&|i| format!("v{i}, ")),
    );
    s.write("a.ts", &source);
    let v = s.query_with(&s.root, "inspect", "run", &["--select", "determinism"]);
    assert!(
        v["incomplete"] == true || v.to_string().contains("last"),
        "{v}"
    );
    let names = |f: &dyn Fn(usize) -> String| (0..20).map(f).collect::<String>();
    let source = format!(
        "{}export async function run(){{ {} await 0; {} }}\n",
        names(&|i| format!("let v{i} = {i}\n")),
        names(&|i| format!("const o{i} = v{i}; ")),
        names(&|i| format!("v{i} = o{i} + 1; ")),
    );
    let s = Sandbox::new();
    s.write("a.ts", &source);
    let flags = ["--intent", "retry", "--limit", "50"];
    let v = s.query_with(&s.root, "inspect", "run", &flags);
    assert_eq!(v["state_across_await"].as_array().unwrap().len(), 20, "{v}");
}

#[test]
fn comparison_includes_the_arguments_of_calls() {
    let s = Sandbox::new();
    let code = |n: u8| {
        format!(
            "function persist(id){{ db.insert(id) }}\nexport function run(){{ persist({n}) }}\n"
        )
    };
    s.write("a.ts", &code(1));
    let q = json!({"op":"inspect","name":"run","file":"a.ts","save_result":true});
    let id = super::edit::mcp(&s, q, false)["handle"].clone();
    s.write("a.ts", &code(2));
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    assert!(v["changed"]["sequence"].to_string().contains("id=2"), "{v}");
}

#[test]
fn destructured_namespaces_are_uses() {
    let s = Sandbox::new();
    s.write("a.ts", "export function save(){ db.insert(1) }\n");
    s.write(
        "b.ts",
        "import * as api from './a'\nconst { save } = api\nexport function one(){ save() }\n",
    );
    s.write(
        "c.ts",
        "import * as api from './a'\nexport function two(){ const { save: store } = api; store() }\n",
    );
    let flags = ["--from", "a.ts", "--select", "uses"];
    let v = s.query_with(&s.root, "inspect", "save", &flags);
    let calls: Vec<_> = v["uses"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["access"] == "call")
        .map(|u| u["owner"].as_str().unwrap())
        .collect();
    assert_eq!(calls, ["one", "two"], "{v}");
}

#[test]
fn what_is_done_when_a_handler_or_a_finalizer_fails() {
    let left = |code: &str| {
        let (v, _) = steps(code, "retry");
        let last = v["sequence"]["items"].as_array().unwrap().len();
        let rows = v["after_failure"]["items"].as_array().unwrap();
        let row = rows.iter().find(|r| r["step"] == last).unwrap();
        let all = row["after"].as_array().unwrap().iter();
        all.map(|r| (r["step"].as_u64().unwrap(), r["certain"] == true))
            .collect::<Vec<_>>()
    };
    // The parse can fail between both steps of the block.
    let code = "export function run(text){ try { db.insert(1); JSON.parse(text); db.insert(2) } finally { db.insert(3) } }";
    assert_eq!(left(code), [(1, true), (2, false)]);
    let code = "export function run(text){ try { db.insert(1); JSON.parse(text); db.insert(2) } catch (e) { db.insert(3); throw e } }";
    let rows = steps(code, "retry").0;
    assert!(rows["after_failure"]
        .to_string()
        .contains("may have ended before"));
    // A generator runs together with the loop.
    let code = "function* g(){ db.insert(1); yield 1 }\nexport function run(){ for (const x of g()) {} db.insert(2) }";
    assert_eq!(left(code), [(1, false)]);
}

#[test]
fn a_lost_daemon_is_no_failed_query() {
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let s = Sandbox::new();
    s.write("a.ts", "export function run(){}\n");
    let failed = s.cmd().arg("callers").arg(&s.root).output().unwrap();
    assert_eq!(failed.status.code(), Some(1));
    // Something accepts the request and ends without a reply.
    let state = s.dir.path().join("gone");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let listener = UnixListener::bind(state.join("sock")).unwrap();
    let server = std::thread::spawn(move || drop(listener.accept().unwrap()));
    let mut cmd = s.cmd();
    cmd.env("ASTLYNX_HOME", &state);
    let lost = cmd.arg("callers").arg(&s.root).arg("run").output().unwrap();
    server.join().unwrap();
    assert_eq!(lost.status.code(), Some(69), "{lost:?}");
    assert!(String::from_utf8_lossy(&lost.stderr).contains("daemon ended"));
}
