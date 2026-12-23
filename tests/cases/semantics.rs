//! JavaScript semantics that decide whether a card is right. Each row gives
//! the fewest and most runs of one effect kind per normal return.
use super::*;

/// `None` as the upper bound means any number.
pub(super) type Bounds = (u64, Option<u64>);

pub(super) struct Case {
    name: &'static str,
    source: &'static str,
    kind: &'static str,
    bounds: Option<Bounds>,
}

pub(super) const fn case(
    name: &'static str,
    kind: &'static str,
    bounds: Option<Bounds>,
    source: &'static str,
) -> Case {
    Case {
        name,
        source,
        kind,
        bounds,
    }
}

pub(super) const ONE: Option<Bounds> = Some((1, Some(1)));
pub(super) const MAYBE: Option<Bounds> = Some((0, Some(1)));
pub(super) const ANY: Option<Bounds> = Some((0, None));

const CASES: &[Case] = &[
    case(
        "local method with a familiar name keeps its own effect",
        "db.write",
        ONE,
        "const http = { post(){ db.insert(1) } }\nexport function run(){ http.post() }",
    ),
    case(
        "and is not called a request",
        "network",
        None,
        "const http = { post(){ db.insert(1) } }\nexport function run(){ http.post() }",
    ),
    case(
        "its throw ends the caller",
        "event",
        None,
        "const http = { post(){ db.insert(1); throw new Error() } }\nexport function run(){ http.post(); bus.emit(1) }",
    ),
    case(
        "the target is evaluated before the value",
        "db.write",
        ONE,
        "function target(){ db.insert(1); return {} as any }\nfunction fail(): any { throw new Error() }\nexport function run(){ target().value = fail() }",
    ),
    case(
        "optional call on null",
        "db.write",
        None,
        "export function run(){ const cb: any = null; cb?.(db.insert(1)) }",
    ),
    case(
        "the receiver of an optional call always runs",
        "db.write",
        ONE,
        "function client(){ db.insert(1); return globalThis.thing as any }\nexport function run(){ client()?.send() }",
    ),
    case(
        "bound arguments",
        "db.write",
        ONE,
        "function write(on?: boolean){ if(on) db.insert(1) }\nexport function run(){ write.bind(null, true)() }",
    ),
    case(
        "bound false",
        "db.write",
        None,
        "function write(on?: boolean){ if(on) db.insert(1) }\nexport function run(){ write.bind(null, false)() }",
    ),
    case(
        "spread of an empty literal",
        "db.write",
        ONE,
        "function write(on?: boolean){ if(on) db.insert(1) }\nexport function run(){ write(...[], true) }",
    ),
    case(
        "spread of an unknown list",
        "db.write",
        MAYBE,
        "function write(a?: any, b = false){ if(b) db.insert(1) }\nexport function run(xs: any[]){ (write as any)(...xs) }",
    ),
    case(
        "unknown callback of an iterator",
        "dispatch",
        ANY,
        "export function run(xs: number[], cb: (x: number) => void){ xs.forEach(cb) }",
    ),
    case(
        "a built-in callback is known",
        "dispatch",
        None,
        "export function run(xs: number[]){ return xs.filter(Boolean) }",
    ),
    case(
        "a throw for each item of a possibly empty list",
        "db.write",
        ONE,
        "export function run(xs: number[]){ xs.forEach(() => { throw Error() }); db.insert(1) }",
    ),
    case(
        "callback of an ignored promise",
        "event",
        MAYBE,
        "export function run(p: Promise<void>){ p.then(() => bus.emit(1)) }",
    ),
    case(
        "callback of an awaited promise",
        "event",
        ONE,
        "export async function run(p: Promise<void>){ await p.then(() => { bus.emit(1) }) }",
    ),
    case(
        "one of two promise callbacks",
        "event",
        ONE,
        "export async function run(p: Promise<void>){ await p.then(() => { bus.emit(1) }, () => { bus.emit(2) }) }",
    ),
    case(
        "calls that Promise.all awaits",
        "db.write",
        Some((2, Some(2))),
        "async function save(x: number){ await fetch('/a'); db.insert(x) }\nexport async function run(){ await Promise.all([save(1), save(2)]) }",
    ),
    case(
        "a loop that never starts",
        "db.write",
        None,
        "export function run(){ while(false) db.insert(1) }",
    ),
    case(
        "the test of a loop runs again",
        "db.write",
        Some((1, None)),
        "function poll(){ db.insert(1); return Math.random() > 0.5 }\nexport function run(){ while(poll()){ } }",
    ),
    case(
        "effect of a case test",
        "db.write",
        ONE,
        "function key(){ db.insert(1); return 2 }\nexport function run(x: number){ switch(x){ case key(): break } }",
    ),
    case(
        "exclusive cases",
        "event",
        ONE,
        "export function run(x: string){ switch(x){ case 'a': bus.emit(1); break; default: bus.emit(2) } }",
    ),
    case(
        "fall through",
        "event",
        Some((0, Some(2))),
        "export function run(x: string){ switch(x){ case 'a': bus.emit(1); case 'b': bus.emit(2) } }",
    ),
    case(
        "known case",
        "event",
        ONE,
        "function send(x: string){ switch(x){ case 'a': bus.emit(1); break; case 'b': db.insert(1) } }\nexport function run(){ send('a') }",
    ),
    case(
        "the last spread wins",
        "db.write",
        ONE,
        "export function run(){ const o = { on: false, ...{ on: true } }; if(o.on) db.insert(1) }",
    ),
    case(
        "an unknown spread may win",
        "db.write",
        MAYBE,
        "export function run(more: any){ const o = { on: false, ...more }; if(o.on) db.insert(1) }",
    ),
    case(
        "a computed write may change any key",
        "db.write",
        MAYBE,
        "export function run(k: string){ const o: any = { on: false }; o[k] = true; if(o.on) db.insert(1) }",
    ),
    case(
        "getter of an object literal",
        "db.write",
        ONE,
        "export function run(){ const o = { get value(){ db.insert(1); return 1 } }; return o.value }",
    ),
    case(
        "setter of an object literal",
        "db.write",
        ONE,
        "export function run(){ const o = { set value(x: number){ db.insert(x) } }; o.value = 1 }",
    ),
    case(
        "a captured callback that is reassigned",
        "db.write",
        ONE,
        "export function run(){ let h = () => { bus.emit(1) }; const call = () => { h() }; call(); h = () => { db.insert(1) }; call() }",
    ),
    case(
        "two calls decide independently",
        "event",
        Some((0, Some(2))),
        "function some(x: number){ if(x > Math.random()) bus.emit(x) }\nexport function run(){ some(1); some(1) }",
    ),
    case(
        "the last entry of a large table",
        "dispatch",
        MAYBE,
        "const table: any = { a(){}, b(){}, c(){}, d(){}, e(){}, f(){}, g(){ db.insert(1) } }\nexport function run(k: string){ table[k]() }",
    ),
    case(
        "mixed return and throw does not end the caller",
        "db.write",
        ONE,
        "const check = (ok) => { if (ok) return; throw Error() }\nexport function run(flag){ check(flag); db.insert('a', {id: 1}) }",
    ),
    case(
        "promise lists start every call",
        "db.write",
        Some((2, Some(2))),
        "async function fail(){ throw Error() }\nasync function save(){ db.insert('a', {id: 1}) }\nexport async function run(){ await Promise.allSettled([fail(), save()]); db.insert('b', {id: 2}) }",
    ),
    case(
        "a rejected list ends the caller",
        "db.write",
        ONE,
        "async function fail(){ throw Error() }\nasync function save(){ db.insert('a', {id: 1}) }\nexport async function run(){ try { await Promise.all([fail(), save()]); bus.emit('x') } catch { } }",
    ),
    case(
        "object alternatives",
        "db.write",
        MAYBE,
        "export function run(flag){ const o = flag ? {enabled: false} : {enabled: true}; if (o.enabled) db.insert('a', {id: 1}) }",
    ),
    case(
        "object or unknown",
        "db.write",
        MAYBE,
        "export function run(flag, text){ const o = flag ? {enabled: false} : JSON.parse(text); if (o.enabled) db.insert('a', {id: 1}) }",
    ),
    case(
        "a write through a shared name",
        "db.write",
        MAYBE,
        "export function run(flag){ const a = {on: 0}, b = {on: 0}; const o = flag ? a : b; o.on = 1; if (a.on) db.insert('a', {id: 1}) }",
    ),
    case(
        "bound alternatives",
        "db.write",
        MAYBE,
        "function write(on){ if (on) db.insert('a', {id: 1}) }\nexport function run(flag){ const f = flag ? write.bind(null, false) : write.bind(null, true); f() }",
    ),
    case(
        "factory alternatives",
        "db.write",
        MAYBE,
        "const make = (on) => () => { if (on) db.insert('a', {id: 1}) }\nexport function run(flag){ const f = flag ? make(false) : make(true); f() }",
    ),
    case(
        "captured objects change",
        "db.write",
        ONE,
        "export function run(){ const o = {}; const save = () => { if (o.ready) db.insert('a', {id: 1}) }; save(); o.ready = true; save() }",
    ),
    case(
        "captured state of a factory changes",
        "db.write",
        Some((0, Some(2))),
        "function make(){ let ready = false; return {set: () => { ready = true }, save: () => { if (ready) db.insert('a', {id: 1}) }} }\nexport function run(){ const o = make(); const go = () => o.save(); go(); o.set(); go() }",
    ),
    case(
        "compound assignment result",
        "db.write",
        ONE,
        "export function run(){ let n = 1; if (n += 0) db.insert('a', {id: 1}) }",
    ),
    case(
        "skipped logical assignment",
        "db.write",
        ONE,
        "function fail(){ throw Error() }\nexport function run(){ let n = 1; n ||= fail(); db.insert('a', {id: 1}) }",
    ),
    case(
        "optional call skips its arguments",
        "db.write",
        ONE,
        "function fail(){ throw Error() }\nexport function run(cb){ cb?.(fail()); db.insert('a', {id: 1}) }",
    ),
    case(
        "optional member skips its key",
        "db.write",
        ONE,
        "function fail(){ throw Error() }\nexport function run(o){ o?.[fail()]; db.insert('a', {id: 1}) }",
    ),
    case(
        "throwing default",
        "db.write",
        ONE,
        "function fail(){ throw Error() }\nexport function run(x = fail()){ db.insert('a', {id: 1}) }",
    ),
    case(
        "client factory",
        "network",
        ONE,
        "import axios from 'axios'\nconst client = axios.create()\nexport function run(){ return client.post('/charge') }",
    ),
    case(
        "reply methods",
        "network",
        ONE,
        "import axios from 'axios'\nconst client = axios.create()\nexport async function run(){ const r = await client.get('/a'); return r.json() }",
    ),
    case(
        "static getter",
        "db.write",
        ONE,
        "class Config { static get value(){ db.insert('a', {id: 1}); return 1 } }\nexport function run(){ return Config.value }",
    ),
    case(
        "static setter",
        "db.write",
        ONE,
        "class Config { static set value(v){ db.insert('a', {id: v}) } }\nexport function run(){ Config.value = 2 }",
    ),
    case(
        "super method",
        "db.write",
        ONE,
        "class A { save(){ db.insert('a', {id: 1}) } }\nclass B extends A { save(){ super.save() } }\nexport function run(){ new B().save() }",
    ),
    case(
        "assignment pattern getter",
        "db.write",
        ONE,
        "export function run(){ let x; ({x} = {get x(){ db.insert('a', {id: 1}); return 1 }}); return x }",
    ),
    case(
        "spread order",
        "db.write",
        ONE,
        "export function run(){ try { return {...{get z(){ db.insert('a', {id: 1}); return 1 }, get a(){ throw Error() }}} } catch { } }",
    ),
    case(
        "ignored async call",
        "db.write",
        MAYBE,
        "async function save(){ await fetch('/x'); db.insert('a', {id: 1}) }\nexport function run(){ save() }",
    ),
    case(
        "continue goes to the update",
        "db.write",
        ANY,
        "export function run(){ for (let i = 0; i < 2; db.insert('a', {id: i++})) { continue } }",
    ),
    case(
        "break skips the test",
        "db.write",
        None,
        "export function run(){ do { break } while (db.insert('a', {id: 1})) }",
    ),
    case(
        "no case matches",
        "db.write",
        None,
        "export function run(){ switch (1) { case 2: db.insert('a', {id: 1}); break; default: return } }",
    ),
    case(
        "no failure to catch",
        "db.write",
        None,
        "export function run(){ try { return 1 } catch { db.insert('a', {id: 1}) } }",
    ),
    case(
        "property reads can fail",
        "db.write",
        MAYBE,
        "export function run(o){ try { return o.x } catch { db.insert('a', {id: 1}) } }",
    ),
    case(
        "a missing function throws",
        "db.write",
        None,
        "export function run(){ const f = null; f(); db.insert('a', {id: 1}) }",
    ),
    case(
        "a parameter named undefined",
        "db.write",
        ONE,
        "function save(undefined){ if (undefined) db.insert('a', {id: 1}) }\nexport function run(){ save(true) }",
    ),
    case(
        "the second argument of map is no callback",
        "db.write",
        None,
        "export function run(items){ return items.map((x) => x, () => db.insert('a', {id: 1})) }",
    ),
    case(
        "unknown comparator",
        "dispatch",
        ANY,
        "export function run(items, by){ return [...items].sort(by) }",
    ),
    case(
        "unknown promise callback",
        "dispatch",
        MAYBE,
        "export function run(p: Promise<void>, cb: () => void){ return p.then(cb) }",
    ),
    case(
        "rejection handlers give a result",
        "db.write",
        MAYBE,
        "export async function run(p){ const ok = await p.then(() => false, () => true); if (ok) db.insert('a', {id: 1}) }",
    ),
    case(
        "bound arguments of the inspected function",
        "db.write",
        None,
        "function write(on){ if (on) db.insert('a', {id: 1}) }\nexport const run = write.bind(null, false)",
    ),
];

#[test]
fn bounds_follow_the_language() {
    check(CASES);
}

pub(super) fn check(cases: &[Case]) {
    let s = Sandbox::new();
    for (i, c) in cases.iter().enumerate() {
        s.write(&format!("c{i}.ts"), c.source);
    }
    let mut wrong = vec![];
    for (i, c) in cases.iter().enumerate() {
        let file = format!("c{i}.ts");
        let flags = ["--from", &file, "--intent", "retry"];
        let v = s.query_with(&s.root, "inspect", "run", &flags);
        let row = v["effect_kinds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["kind"] == c.kind);
        let found = row.map(|k| (k["at_least"].as_u64().unwrap(), k["at_most"].as_u64()));
        if found != c.bounds {
            wrong.push(format!("{}: {found:?}, not {:?}", c.name, c.bounds));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Analysis of these programs must end, with the gap reported.
#[test]
fn recursion_and_growth_are_bounded() {
    let mut text = String::from("export function run(){ const a0 = 'xxxxxxxxxxxxxxxx';");
    for i in 1..60 {
        text += &format!("const a{i} = a{0} + a{0};", i - 1);
    }
    text += "return a59 }";
    let deep = format!(
        "export function run(){{ return {}1{} }}",
        "(".repeat(900),
        ")".repeat(900)
    );
    for source in [
        "class Node { child: any = Math.random() < 0.1 ? new Node() : null }\nexport function run(){ return new Node() }",
        &text,
        &deep,
    ] {
        let s = Sandbox::new();
        s.write("a.ts", source);
        s.query_with(&s.root, "inspect", "run", &[]);
    }
    let s = Sandbox::new();
    s.write("a.ts", "import { x } from './b'\nexport { x }\n");
    s.write("b.ts", "import { x } from './a'\nexport { x }\n");
    s.write(
        "c.ts",
        "import { x } from './a'\nexport function run(){ x() }\n",
    );
    let v = s.get("inspect", "run");
    assert_eq!(v["incomplete"], true);
}

pub(super) fn steps(source: &str, intent: &str) -> (Value, Vec<String>) {
    let s = Sandbox::new();
    s.write("a.ts", source);
    let v = s.query_with(&s.root, "inspect", "run", &["--intent", intent]);
    let kinds = v["sequence"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["kind"].as_str().unwrap().to_owned())
        .collect();
    (v, kinds)
}

#[test]
fn fields_follow_the_base_constructor() {
    let (v, kinds) = steps(
        "class A { constructor(){ db.insert(1) } }\nclass B extends A { x = bus.emit(1); constructor(){ super() } }\nexport function run(){ new B() }",
        "retry",
    );
    assert_eq!(kinds, ["db.write", "event"], "{v}");
}

#[test]
fn transactions_do_not_hide_outside_effects() {
    let (v, _) = steps(
        "export async function run(o: any){ await db.transaction(async () => { await db.insert(o); bus.emit(o); if(!o.ok) throw new Error() }) }",
        "retry",
    );
    let after = v["after_failure"].to_string();
    assert!(after.contains("\"event\""), "{v}");
    assert!(after.contains("may_roll_back"), "{v}");
}

#[test]
fn a_compound_assignment_that_suspends_can_lose_an_update() {
    let race = |body: &str| {
        let source = format!("let n = 0\nexport async function run(){{ {body} }}");
        let (v, _) = steps(&source, "parallelize");
        v["state_across_await"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    };
    assert!(race("n += await fetch('/x')"));
    assert!(!race("const x = await fetch('/x'); n += x"));
    assert!(!race("await fetch('/x'); n++"));
}

#[test]
fn an_unawaited_rejection_is_not_caught() {
    let caught = |body: &str| {
        let source = format!(
            "async function fail(){{ await fetch('/x'); throw new Error() }}\nexport async function run(){{ try {{ {body} }} catch {{}} }}"
        );
        let (v, _) = steps(&source, "retry");
        v["sequence"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "error" && r["caught"] == true)
    };
    assert!(caught("await fail()"));
    assert!(!caught("fail()"));
    assert!(!caught("const p = fail()"));
}

#[test]
fn key_stability_is_only_claimed_with_support() {
    let repeat = |key: &str| {
        let source = format!(
            "export function run(id: string){{ return fetch('/x', {{ method: 'POST', headers: {{ 'idempotency-key': {key} }} }}) }}"
        );
        let (v, _) = steps(&source, "retry");
        v["protection"]["idempotency_keys"][0]["repeat"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(repeat("id").contains("the same key"));
    assert!(repeat("`pay-${id}`").contains("the same key"));
    assert!(repeat("process.env.KEY").contains("unknown"));
    assert!(repeat("String(Date.now())").contains("can send another"));
    assert!(repeat("crypto.randomUUID()").contains("can send another"));
}

#[test]
fn frozen_objects_and_contracts() {
    let stable = |init: &str| {
        let source = format!("const cfg = {init}\nexport function change(){{ share(cfg) }}\nexport function run(){{ return cfg.a }}");
        let (v, _) = steps(&source, "cache");
        v["inputs"]["items"][0]["stable"].clone()
    };
    assert_eq!(stable("Object.freeze({ a: 1 })"), "yes");
    assert_ne!(stable("Object.freeze({ a: { b: 1 } })"), "yes");
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "let rate = 1\nexport function change(){ rate = 2 }\nexport function run(){ return rate }",
    );
    s.write(
        ".astlynx.json",
        r#"{"contracts":{"run":{"determinism":true}}}"#,
    );
    let v = s.query_with(&s.root, "inspect", "run", &["--intent", "cache"]);
    assert_eq!(v["possible_conflicts"], json!(["determinism"]), "{v}");
}

#[test]
fn renamed_and_default_exports_are_uses() {
    let s = Sandbox::new();
    s.write(
        "store.ts",
        "export default function save(){ db.insert(1) }\n",
    );
    s.write("other.ts", "export function put(){ db.insert(1) }\n");
    s.write("index.ts", "export { put as persist } from './other'\n");
    s.write(
        "app.ts",
        "import write from './store'\nimport { persist } from './index'\nwrite()\npersist()\n",
    );
    for (name, line) in [("save", 3), ("put", 4)] {
        let v = s.query_with(&s.root, "inspect", name, &["--select", "uses"]);
        let hit = v["uses"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["path"] == "app.ts" && u["line"] == line && u["access"] == "call");
        assert!(hit, "{v}");
    }
}

#[test]
fn a_function_from_a_factory_keeps_both_places() {
    let s = Sandbox::new();
    s.write(
        "make.ts",
        "// a\nexport function make(on: boolean){ return () => { if(on) db.insert(1) } }\n",
    );
    s.write(
        "use.ts",
        &format!(
            "import {{ make }} from './make'\n{}\nexport const run = make(true)\nexport function go(){{ run() }}\n",
            "// filler\n".repeat(80)
        ),
    );
    let v = s.get("inspect", "run");
    assert_eq!(v["location"]["path"], "use.ts");
    let source = v["source"].to_string();
    assert!(
        source.contains("make(true)") && source.contains("if(on)"),
        "{v}"
    );
    assert!(v["uses"].to_string().contains("run()"), "{v}");
    assert_eq!(v["effect_kinds"][0]["at_least"], 1, "{v}");
}

#[test]
fn source_has_a_ceiling() {
    let s = Sandbox::new();
    // Every helper of a thin wrapper is wanted, but not at any price.
    let helpers: String = (0..8)
        .map(|i| {
            let body = "  log('some text that takes a little room')\n".repeat(150);
            format!("function h{i}(log){{\n{body}}}\n")
        })
        .collect();
    let calls: String = (0..8).map(|i| format!("h{i}(log); ")).collect();
    s.write(
        "b.ts",
        &format!("{helpers}export function all(log){{ {calls} }}\n"),
    );
    let v = s.get("inspect", "all");
    let lines = v["source"]["items"][0]["lines"].as_array().unwrap();
    let bytes: usize = lines.iter().map(|l| l.as_str().unwrap().len() + 1).sum();
    assert!((8_000..=16_000).contains(&bytes), "{bytes}");
    assert!(!v["source"]["omitted"].as_array().unwrap().is_empty());
    s.write(
        "a.ts",
        &format!(
            "export function run(){{ return [{}] }}",
            "1234567,".repeat(20_000)
        ),
    );
    let v = s.get("inspect", "run");
    let source = v["source"].to_string();
    assert!(
        source.len() < 2_000 && source.contains("more characters"),
        "{}",
        source.len()
    );
}

/// The code behind a constant receiver is evaluated once without a record.
#[test]
fn the_card_shows_the_code_that_answers_the_next_question() {
    let s = Sandbox::new();
    s.write(
        "store.ts",
        "const rows = new Map<string, string[]>()\nexport const db = {\n  async insert(name: string, row: string) {\n    rows.get(name)?.push(row)\n  },\n}\n// pad\n",
    );
    let bookkeeping = "  this.a = 1\n".repeat(12);
    s.write(
        "a.ts",
        &format!(
            "import {{ db }} from './store'\nlet rate = 1\nexport function setRate(next: number) {{\n  rate = next\n}}\n{}export class Box {{\n a = 0\n tidy() {{\n{bookkeeping} }}\n step() {{ this.tidy() }}\n async run(id: string) {{\n  this.step()\n  await db.insert('x', id)\n  return rate\n }}\n}}\n",
            "// filler\n".repeat(40)
        ),
    );
    let v = s.query_with(&s.root, "inspect", "run", &[]);
    let shown = v["source"].to_string();
    for text in ["rate = next", "step() { this.tidy() }"] {
        assert!(shown.contains(text), "{text}: {v}");
    }
    // Long indirect bookkeeping is named instead.
    assert!(!shown.contains("this.a = 1"), "{v}");
    let omitted = v["source"]["omitted"].as_array().unwrap();
    let omitted: Vec<_> = omitted
        .iter()
        .map(|o| (o["name"].as_str(), o["start"].as_u64()))
        .collect();
    assert_eq!(omitted, [(Some("Box.tidy"), Some(45))], "{v}");
    // A short implementation tells whether the model is right.
    assert!(shown.contains("rows.get(name)?.push(row)"), "{v}");
}

#[test]
fn a_method_comes_with_the_other_writers_of_its_fields() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        &format!("type Task = {{\n id: string\n}}\nexport class Queue {{\n #tasks = new Set<Task>()\n size = 0\n add(t: Task) {{\n  this.#tasks.add(t)\n }}\n count() {{\n{}  return this.size\n }}\n clear() {{\n  this.#tasks.clear()\n }}\n}}\n", "  // filler\n".repeat(150)),
    );
    let v = s.query_with(&s.root, "inspect", "clear", &["--select", "source"]);
    let shown = v["source"].to_string();
    for text in ["#tasks = new Set", "id: string", "this.#tasks.add(t)"] {
        assert!(shown.contains(text), "{text}: {v}");
    }
    assert!(!shown.contains("return this.size"), "{v}");
}

#[test]
fn a_table_that_nobody_else_can_reach_is_constant() {
    let stable = |code: &str| {
        let s = Sandbox::new();
        s.write(
            "a.ts",
            &format!("{code}\nexport function run(k){{ return RATES[k] }}\n"),
        );
        let v = s.query_with(&s.root, "inspect", "run", &["--select", "inputs"]);
        v["inputs"]["items"][0]["stable"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(stable("const RATES: any = { a: 1 }"), "yes");
    for code in [
        "export const RATES: any = { a: 1 }",
        "const RATES: any = { a: {} }",
        "const RATES: any = { a: 1 }\nexport const all = globalThis.x ? RATES : 1",
        "const RATES: any = { a: 1 }\nexport const all = RATES.valueOf()",
        "const RATES: any = { a: 1 }\nexport { RATES }",
        "const RATES: any = { a: 1 }\nexport function set(k){ RATES[k] = 2 }",
    ] {
        assert_ne!(stable(code), "yes", "{code}");
    }
}

#[test]
fn comparison_sees_order_gaps_and_assigned_functions() {
    let s = Sandbox::new();
    let body = |b: &str| format!("export const box: any = {{}}\nbox.run = function(){{ {b} }}\n");
    s.write("a.ts", &body("db.insert(1); bus.emit(1)"));
    let v = s.query_with(
        &s.root,
        "inspect",
        "run",
        &["--from", "a.ts", "--save-result"],
    );
    let id = v["handle"].as_str().unwrap().to_owned();
    let compare = || super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    assert_eq!(compare()["changed"], json!({}));
    s.write("a.ts", &body("bus.emit(1); db.insert(1)"));
    let v = compare();
    assert_eq!(
        v["changed"]["sequence"]["moved"].as_array().unwrap().len(),
        1,
        "{v}"
    );
    s.write("a.ts", &body("unknown.call(); bus.emit(1); db.insert(1)"));
    let v = compare();
    assert_eq!(v["incomplete"], true);
    assert!(v["gaps"].to_string().contains("after"), "{v}");
}

#[test]
fn types_belong_to_the_selected_position() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "class A { save(): string { return '' } }\nclass B { save(): number { return 1 } }\nclass C { save(): boolean { return true } }\n",
    );
    let v = s.query_with(&s.root, "inspect", "C.save", &["--select", "type"]);
    assert_eq!(v["type"], ": boolean", "{v}");
}

#[test]
fn values_shared_by_many_literals_do_not_explode() {
    let mut code = String::new();
    for i in 0..5 {
        let of = if i == 0 {
            "1".into()
        } else {
            format!("o{}", i - 1)
        };
        let props: Vec<_> = (0..100).map(|k| format!("k{k}: {of}")).collect();
        code.push_str(&format!("const o{i} = {{{}}}\n", props.join(", ")));
    }
    let (v, _) = steps(
        &format!("const use = (o) => db.insert('a', o)\nexport function run(){{\n{code}use(o4); use(o4) }}"),
        "retry",
    );
    assert_eq!(v["effect_kinds"][0]["at_most"], 2, "{v}");
}

#[test]
fn layered_barrels_are_searched_once() {
    let s = Sandbox::new();
    for layer in 0..9 {
        for i in 0..5 {
            let next: String = match layer {
                8 => String::new(),
                _ => (0..5)
                    .map(|n| format!("export * from './l{}_{n}'\n", layer + 1))
                    .collect(),
            };
            s.write(
                &format!("l{layer}_{i}.ts"),
                &format!("{next}export const own{layer}{i} = 1\n"),
            );
        }
    }
    s.write(
        "a.ts",
        "import { absent } from './l0_0'\nexport function run(){ return absent() }\n",
    );
    let v = s.query_with(&s.root, "inspect", "run", &[]);
    assert_eq!(v["incomplete"], true, "{v}");
    // Two ways to one binding are not a conflict.
    s.write(
        "base.ts",
        "export function save(){ db.insert('a', {id: 1}) }\n",
    );
    s.write("x.ts", "export * from './base'\n");
    s.write("y.ts", "export * from './base'\n");
    s.write("both.ts", "export * from './x'\nexport * from './y'\n");
    s.write(
        "b.ts",
        "import { save } from './both'\nexport function go(){ save() }\n",
    );
    let v = s.query_with(&s.root, "inspect", "go", &[]);
    assert_eq!(v["effect_kinds"][0]["kind"], "db.write", "{v}");
}

#[test]
fn static_state_is_an_input() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export class Config { static rate = 1; rate = 5 }\nexport function run(){ return Config.rate }\nexport function change(){ Config.rate = 2 }\nexport function other(){ new Config().rate = 3 }\n",
    );
    let v = s.query_with(&s.root, "inspect", "run", &["--intent", "cache"]);
    let row = &v["inputs"]["items"][0];
    assert_eq!(
        (&row["name"], &row["stable"]),
        (&json!("Config.rate"), &json!("no")),
        "{v}"
    );
    let writers: Vec<_> = row["writers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["owner"])
        .collect();
    assert_eq!(writers, ["change"], "{v}");
}

#[test]
fn branches_that_exclude_each_other_are_no_race() {
    let race = |body: &str| {
        let (v, _) = steps(
            &format!("let n = 0\nexport async function run(flag){{ {body} }}"),
            "retry",
        );
        v["state_across_await"].is_array()
    };
    assert!(!race(
        "if (flag) { const old = n; await fetch('/x'); return old } else { n = 1 }"
    ));
    assert!(race("const old = n; await fetch('/x'); n = old + 1"));
}

#[test]
fn a_bounded_analysis_keeps_its_handle_and_says_so() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "const METHOD = 'GET'\nexport function run(n: number): number {\n  fetch('/charge', {method: METHOD})\n  return n ? run(n - 1) : 0\n}\n",
    );
    let v = super::edit::mcp(
        &s,
        json!({"op":"inspect","name":"run","save_result":true}),
        false,
    );
    let text = report(&s, "inspect", &["run"]);
    assert!(text.contains("incomplete: "), "{text}");
    // The request changes although every call keeps its text.
    s.write(
        "a.ts",
        "const METHOD = 'POST'\nexport function run(n: number): number {\n  fetch('/charge', {method: METHOD})\n  return n ? run(n - 1) : 0\n}\n",
    );
    let after = super::edit::mcp(&s, json!({"op":"inspect","compare":v["handle"]}), false);
    assert!(
        after["changed"]["sequence"].to_string().contains("POST"),
        "{after}"
    );
}

#[test]
fn an_owner_is_found_behind_many_other_declarations() {
    let s = Sandbox::new();
    let many: String = (0..300)
        .map(|i| format!("export class C{i} {{ save(){{ return {i} }} }}\n"))
        .collect();
    s.write(
        "a.ts",
        &format!("{many}export class Last {{ save(){{ db.insert('a', {{id: 1}}) }} }}\n"),
    );
    let v = s.query_with(&s.root, "inspect", "save", &["--owner", "Last"]);
    assert_eq!(
        (&v["status"], &v["owner"]),
        (&json!("resolved"), &json!("Last")),
        "{v}"
    );
}

#[test]
fn a_result_of_arguments_and_constants_is_named_as_such() {
    let basis = |code: &str| {
        let (v, _) = steps(code, "cache");
        v["properties"]["determinism"]["basis"].is_string()
    };
    let prices = "const PRICES: Readonly<Record<string, number>> = { pen: 2 }\n";
    assert!(basis(&format!("{prices}export function run(sku: string, n: number){{ const p = PRICES[sku]; if (!p) throw new Error(sku); return p * n }}")));
    for body in [
        "return PRICES[sku] * Date.now()",
        "return PRICES[sku] * rate",
        "if (rate > 1) return 1; return 2",
        "return sku + (globalThis as any).tenant",
        "return load(sku)",
    ] {
        let code = format!("{prices}declare function load(x: any): any\nlet rate = 1\nexport function set(x: number){{ rate = x }}\nexport function run(sku: any){{ {body} }}");
        assert!(!basis(&code), "{body}");
    }
}

#[test]
fn the_little_rest_of_a_file_is_shown() {
    let s = Sandbox::new();
    let filler = |n: usize| "// note\n".repeat(n);
    let code = "export function run(){ return 1 }\n";
    let whole = |n: usize, flags: &[&str]| {
        s.write("a.ts", &format!("{code}{}", filler(n)));
        let v = s.query_with(&s.root, "inspect", "run", flags);
        let file = &v["source"]["items"][0];
        file["lines"].as_array().unwrap().len() as u64 == file["file_lines"].as_u64().unwrap()
    };
    assert!(whole(24, &[]));
    assert!(!whole(60, &[]));
    assert!(!whole(24, &["--select", "source"]));
}
