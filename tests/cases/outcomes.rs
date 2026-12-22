//! What different ways through the code leave behind: objects, promises,
//! containers and failures.
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a call that may not happen does not define a property",
        "db.write",
        MAYBE,
        "function enable(o){ o.ready = true }\nexport function run(flag){ const o: any = {}; if (flag) enable(o); if (!o.ready) db.insert(1) }",
    ),
    case(
        "nor does the right side of a logical expression",
        "db.write",
        MAYBE,
        "function enable(o){ o.ready = true }\nexport function run(flag){ const o: any = {}; flag && enable(o); if (!o.ready) db.insert(1) }",
    ),
    case(
        "nor code behind an early return of the callee",
        "db.write",
        MAYBE,
        "function set(o){ o.ready = true }\nfunction enable(o, flag){ if (flag) return; set(o) }\nexport function run(flag){ const o: any = {}; enable(o, flag); if (!o.ready) db.insert(1) }",
    ),
    case(
        "nor a callback that runs later",
        "db.write",
        MAYBE,
        "export function run(){ const o: any = {}; setTimeout(() => { o.ready = true }, 1); if (!o.ready) db.insert(1) }",
    ),
    case(
        "nor the callback of a possibly empty list",
        "db.write",
        MAYBE,
        "export function run(xs: number[]){ const o: any = {}; xs.forEach(() => { o.ready = true }); if (!o.ready) db.insert(1) }",
    ),
    case(
        "a call that certainly happens does",
        "db.write",
        None,
        "function enable(o){ o.ready = true }\nexport function run(){ const o: any = {}; enable(o); if (!o.ready) db.insert(1) }",
    ),
    case(
        "deleting an accessor in one branch",
        "db.write",
        MAYBE,
        "export function run(flag){ const o: any = {get x(){ db.insert(1); return 1 }}; if (flag) delete o.x; return o.x }",
    ),
    case(
        "a project method with a familiar name runs once",
        "network",
        ONE,
        "const db = { insert(o){ if (!o.sent) fetch('/x'); o.sent = true } }\nexport function run(){ db.insert({}) }",
    ),
    case(
        "one alternative of a promise list rejects",
        "db.write",
        ONE,
        "export async function run(flag){ await Promise.all([flag ? Promise.reject(1) : 0]); db.insert(1) }",
    ),
    case(
        "a stored list of promises rejects",
        "db.write",
        None,
        "export async function run(){ const all = [Promise.reject(1)]; await Promise.all(all); db.insert(1) }",
    ),
    case(
        "a stored promise rejects",
        "db.write",
        None,
        "export async function run(){ const p = Promise.reject(1); await p; db.insert(1) }",
    ),
    case(
        "a stored call rejects",
        "db.write",
        None,
        "async function fail(){ throw Error() }\nexport async function run(){ const p = fail(); await p; db.insert(1) }",
    ),
    case(
        "a returned promise rejects",
        "db.write",
        None,
        "function fail(){ return Promise.reject(1) }\nexport async function run(){ await fail(); db.insert(1) }",
    ),
    case(
        "a handler takes a stored rejection",
        "db.write",
        ONE,
        "export async function run(){ const p = Promise.reject(1).catch(() => 2); await p; db.insert(1) }",
    ),
    case(
        "a callback that returns a rejected promise",
        "db.write",
        None,
        "export async function run(p){ await p.then(() => Promise.reject(1)); db.insert(1) }",
    ),
    case(
        "the callback behind a rejection never runs",
        "db.write",
        None,
        "export async function run(){ await Promise.reject(1).then(() => { db.insert(1) }) }",
    ),
    case(
        "a promise whose executor throws",
        "db.write",
        None,
        "export async function run(){ await new Promise(() => { throw Error() }); db.insert(1) }",
    ),
    case(
        "a promise that its executor rejects",
        "db.write",
        None,
        "export async function run(){ await new Promise((_, reject) => { reject(1) }); db.insert(1) }",
    ),
    case(
        "a promise that was resolved before the throw",
        "db.write",
        ONE,
        "export async function run(){ await new Promise((done) => { done(1); throw Error() }); db.insert(1) }",
    ),
    case(
        "a promise that is rejected sometimes",
        "db.write",
        ONE,
        "export async function run(x){ await new Promise((done, reject) => { if (x) reject(1); else done(1) }); db.insert(1) }",
    ),
    case(
        "a property without a value does not end an optional chain",
        "db.write",
        None,
        "export function run(){ const o: any = {x: null}; o?.x.y; db.insert(1) }",
    ),
    case(
        "a write to null ends the call",
        "db.write",
        None,
        "export function run(){ const o: any = null; o.x = 1; db.insert(1) }",
    ),
    case(
        "but only after its value was evaluated",
        "db.write",
        ONE,
        "export function run(){ const o: any = null; try { o.x = db.insert(1) } catch {} }",
    ),
    case(
        "so does delete",
        "db.write",
        None,
        "export function run(){ const o: any = null; delete o.x; db.insert(1) }",
    ),
    case(
        "and a read with an unknown key",
        "db.write",
        None,
        "export function run(k){ const o: any = null; o[k]; db.insert(1) }",
    ),
    case(
        "a detached class method has no receiver",
        "db.write",
        None,
        "class C { save(){ this.write() } write(){ db.insert(1) } }\nexport function run(){ const fn = new C().save; fn() }",
    ),
    case(
        "unless the class binds it",
        "db.write",
        ONE,
        "class C { constructor(){ this.save = this.save.bind(this) } save(){ this.write() } write(){ db.insert(1) } }\nexport function run(){ const fn = new C().save; fn() }",
    ),
    case(
        "or the iterator gets one",
        "db.write",
        ANY,
        "class C { save(){ this.write() } write(){ db.insert(1) } }\nexport function run(xs: number[]){ const c = new C(); xs.forEach(c.save, c) }",
    ),
    case(
        "an override takes a call through this",
        "db.write",
        MAYBE,
        "export class Base { run(){ this.save() } save(){} }\nclass Sub extends Base { save(){ db.insert(1) } }",
    ),
    case(
        "the start value of an empty reduce",
        "db.write",
        ONE,
        "export function run(){ const ok = [].reduce(() => false, true); if (ok) db.insert(1) }",
    ),
    case(
        "the start value of a possibly empty reduce",
        "db.write",
        MAYBE,
        "export function run(xs: number[]){ const ok = xs.reduce(() => false, true); if (ok) db.insert(1) }",
    ),
    case(
        "a list that a loop fills is not empty",
        "db.write",
        ANY,
        "export function run(n){ const xs: any[] = []; for (const x of n) { xs.forEach(() => db.insert(1)); xs.push(x) } }",
    ),
    case(
        "the replacer of stringify",
        "db.write",
        ANY,
        "export function run(){ return JSON.stringify({a: 1}, (k, v) => { db.insert(k); return v }) }",
    ),
    case(
        "the reviver of parse",
        "db.write",
        ANY,
        "export function run(text){ return JSON.parse(text, (k, v) => { db.insert(k); return v }) }",
    ),
    case(
        "toJSON of a serialized object",
        "db.write",
        ONE,
        "export function run(){ return JSON.stringify({toJSON(){ db.insert(1); return 1 }}) }",
    ),
    case(
        "a later case test that fails",
        "db.write",
        MAYBE,
        "function fail(): any { throw Error() }\nexport function run(x){ switch (x) { case 1: db.insert(1); break; case fail(): break } }",
    ),
    case(
        "and ends every other way",
        "event",
        ONE,
        "function fail(): any { throw Error() }\nexport function run(x){ switch (x) { case 1: break; case fail(): break } bus.emit(1) }",
    ),
    case(
        "finally replaces the returned callback",
        "db.write",
        None,
        "export function run(){ try { return () => db.insert(1) } finally { return null } }",
    ),
    case(
        "the tag of a template runs first",
        "db.write",
        None,
        "function tag(): any { throw Error() }\nexport function run(){ tag()`${db.insert(1)}` }",
    ),
    case(
        "a known tag is called",
        "db.write",
        ONE,
        "function tag(parts, x){ if (x) db.insert(1) }\nexport function run(){ tag`${true}` }",
    ),
    case(
        "a static initializer has the class as its receiver",
        "db.write",
        ONE,
        "export function run(){ class C { static save(){ db.insert(1) } static x = this.save() } }",
    ),
    case(
        "and so has a static block",
        "db.write",
        ONE,
        "export function run(){ class C { static save(){ db.insert(1) } static { this.save() } } }",
    ),
    case(
        "a function in a returned list",
        "db.write",
        ANY,
        "export function run(){ return [() => db.insert(1)] }",
    ),
    case(
        "and one that was added later",
        "db.write",
        ANY,
        "export function run(){ const all: any[] = []; all.push(() => db.insert(1)); return all }",
    ),
    case(
        "and those that map has made",
        "db.write",
        ANY,
        "export function run(xs: number[]){ return xs.map((x) => () => db.insert(x)) }",
    ),
    case(
        "and those of a returned map",
        "db.write",
        ANY,
        "export function run(){ const all = new Map(); all.set('a', () => db.insert(1)); return all }",
    ),
    case(
        "a write through a list",
        "db.write",
        MAYBE,
        "export function run(){ const o = {on: false}; const all = [o]; all[0].on = true; if (o.on) db.insert(1) }",
    ),
    case(
        "a deeply nested callback",
        "db.write",
        ANY,
        "export function run(){ return {a: {b: {c: {d: {e: {f: () => db.insert(1)}}}}}} }",
    ),
    case(
        "a case after a default that fails",
        "event",
        MAYBE,
        "export function run(s){ switch (s) { default: { throw Error() } case 1: { bus.emit(1) } } }",
    ),
    case(
        "a function that calls itself",
        "db.write",
        Some((1, None)),
        "export function run(n){ db.insert(1); if (n) run(n - 1) }",
    ),
    case(
        "and one that a getter calls again",
        "db.write",
        Some((1, None)),
        "export function run(){ const o = {get x(){ db.insert(1); return Math.random() > 0.5 && this.x }}; return o.x }",
    ),
    case(
        "a failure that finally hides",
        "db.write",
        MAYBE,
        "export async function run(){ try { await fetch('/x'); db.insert(1) } finally { return } }",
    ),
    case(
        "a loop over a generator",
        "db.write",
        ONE,
        "export function run(){ const all = function* (){ yield 1 }; for (const x of all()) bus.emit(x); db.insert(1) }",
    ),
    case(
        "an unknown key of a known list",
        "db.write",
        MAYBE,
        "export function run(k){ const f = () => db.insert(1); [f, f][k]?.() }",
    ),
    case(
        "a copy of a property that only has a setter",
        "db.write",
        MAYBE,
        "export function run(){ const o = {set x(v){ db.insert(1) }}; Object.assign(o, o) }",
    ),
    case(
        "a write with an unknown key can run a setter",
        "db.write",
        MAYBE,
        "export function run(k){ const o = {set x(v){ db.insert(1) }}; o[k] = 1 }",
    ),
    case(
        "a class inside of a function sees its names",
        "db.write",
        None,
        "export function run(){ const o: any = {}; class C { constructor(){ o.on = true } } new C(); if (!o.on) db.insert(1) }",
    ),
    case(
        "and so does its base",
        "db.write",
        ONE,
        "export function run(){ class A { go(){ db.insert(1) } } class B extends A {} new B().go() }",
    ),
];

#[test]
fn every_way_through_the_code_counts() {
    check(CASES);
}

#[test]
fn copies_of_objects_have_a_budget() {
    let copies = "({...o});\n".repeat(10_000);
    let keys: String = (0..2_000).map(|i| format!("k{i}: {i}, ")).collect();
    let (v, _) = steps(
        &format!(
            "export function run(){{ const o: any = {{'{}': 1, {keys}}}; {copies} }}",
            "x".repeat(200_000)
        ),
        "retry",
    );
    assert_eq!(v["status"], "resolved", "{v}");
    assert_eq!(v["incomplete"], true, "{v}");
}

#[test]
fn fetch_options_replace_the_headers_of_a_request() {
    let repeat = |options: &str| {
        let (v, _) = steps(
            &format!("export function run(id: string, o){{ const req = new Request('/x', {{method: 'POST', headers: {{'idempotency-key': 'a'}}}}); return fetch(req, {options}) }}"),
            "retry",
        );
        v["protection"]["idempotency_keys"][0]["repeat"]
            .as_str()
            .unwrap_or("no key")
            .to_owned()
    };
    for (options, expected) in [
        ("undefined", "for equal arguments"),
        ("{headers: undefined}", "for equal arguments"),
        (
            "{headers: {'idempotency-key': crypto.randomUUID()}}",
            "can send another",
        ),
        ("{headers: {'x-a': 'b'}}", "no key"),
        ("o", "unknown whether"),
        ("{headers: o.headers}", "unknown"),
    ] {
        assert!(
            repeat(options).contains(expected)
                || expected == "unknown" && repeat(options) == "no key",
            "{options}: {}",
            repeat(options)
        );
    }
}

#[test]
fn awaited_callbacks_are_done_before_a_later_failure() {
    let after = |body: &str| {
        let (v, _) = steps(&format!("function save(p){{ return p.then(() => {{ db.insert(1) }}) }}\nexport async function run(p){{ {body}; throw Error() }}"), "retry");
        let rows = v["after_failure"]["items"].as_array().cloned().unwrap();
        let last = rows.last().cloned().unwrap_or_default();
        last["after"][0].clone()
    };
    for body in [
        "await Promise.resolve(1).then(() => { db.insert(1) })",
        "await save(p)",
    ] {
        let row = after(body);
        assert_eq!(row["kind"], "db.write", "{body}: {row}");
        assert!(row.get("why").is_none(), "{body}: {row}");
    }
    // Nobody waits for it, but it can have run.
    let row = after("p.then(() => { db.insert(1) }); await p");
    assert_eq!(
        (&row["certain"], &row["why"]),
        (&json!(false), &json!("not awaited")),
        "{row}"
    );
}

#[test]
fn a_callback_keeps_its_own_handler() {
    let caught = |source: &str| {
        let (v, _) = steps(source, "retry");
        let rows = v["sequence"]["items"].as_array().unwrap().clone();
        rows.iter().find(|r| r["kind"] == "error").unwrap()["caught"] == true
    };
    assert!(!caught("function schedule(){ setTimeout(() => { throw Error() }, 0) }\nexport function run(){ try { schedule() } catch {} }"));
    assert!(caught("function later(p){ return p.then(() => { throw Error() }) }\nexport async function run(p){ try { await later(p) } catch {} }"));
    assert!(!caught("function later(p){ p.then(() => { throw Error() }) }\nexport async function run(p){ try { await later(p) } catch {} }"));
}

#[test]
fn state_of_a_namespace_import_is_an_input() {
    let s = Sandbox::new();
    s.write(
        "config.ts",
        "export let rate = 1\nexport function change(){ rate = 2 }\nexport function help(){}\n",
    );
    s.write("a.ts", "import * as cfg from './config'\nexport function run(){ cfg.help(); return cfg.rate }\nexport function other(){ const {rate} = cfg; return rate }\n");
    for name in ["run", "other"] {
        let v = s.query_with(&s.root, "inspect", name, &["--from", "a.ts"]);
        let inputs = v["inputs"]["items"].as_array().unwrap();
        assert_eq!(inputs.len(), 1, "{v}");
        assert_eq!(
            (&inputs[0]["name"], &inputs[0]["stable"]),
            (&json!("rate"), &json!("no")),
            "{v}"
        );
    }
}

#[test]
fn a_constructor_can_change_shared_state() {
    let stable = |source: &str| {
        let s = Sandbox::new();
        s.write("a.ts", source);
        let v = s.query_with(&s.root, "inspect", "read", &["--from", "a.ts"]);
        v["inputs"]["items"][0]["stable"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(stable("class Config { static rate = 0; constructor(){ Config.rate++ } }\nexport function read(){ return Config.rate }\n"), "no");
    assert_eq!(stable("export class A { rate = 0; constructor(other: A){ other.rate = 2 } read(){ return this.rate } }\n"), "no");
    assert_eq!(stable("export class A { rate = 0; constructor(){ this.rate = 2 } read(){ return this.rate + 1 } }\n"), "no writer found");
    assert_eq!(stable("export class A { rate = 0; constructor(){ setTimeout(() => { this.rate = 2 }, 1) } read(){ return this.rate + 1 } }\n"), "no");
}

#[test]
fn comparison_shows_a_new_race_and_a_long_reorder() {
    let s = Sandbox::new();
    let save = |source: &str| {
        s.write("a.ts", source);
        let q = json!({"op":"inspect","name":"run","file":"a.ts","save_result":true});
        super::edit::mcp(&s, q, false)["handle"].clone()
    };
    let compare = |id: Value, limit: usize| {
        let q = json!({"op":"inspect","compare":id,"limit":limit});
        super::edit::mcp(&s, q, false)
    };
    let code = |a: &str, b: &str| {
        format!("let n = 0\nexport async function run(){{ {a}const old = n; {b}n = old + 1 }}\n")
    };
    let id = save(&code("await 0; ", ""));
    s.write("a.ts", &code("", "await 0; "));
    let v = compare(id, 20);
    assert!(v["changed"]["state"]["added_count"] == 1, "{v}");
    let id = save("export function run(){ bus.emit(1); db.insert(1); fetch('/x') }\n");
    s.write(
        "a.ts",
        "export function run(){ fetch('/x'); db.insert(1); bus.emit(1) }\n",
    );
    let v = compare(id, 1);
    assert_eq!(v["output_limited"], true, "{v}");
    assert_eq!(v["changed"]["sequence"]["moved_count"], 2, "{v}");
}
