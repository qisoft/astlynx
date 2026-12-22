//! Order, identity and shared state: what a value can still be when it is used.
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a factory makes a new object for every call",
        "db.write",
        ONE,
        "function make(): any { return {} }\nexport function run(){ const a = make(), b = make(); a.ready = true; if (!b.ready) db.insert(1) }",
    ),
    case(
        "and new captured state",
        "db.write",
        MAYBE,
        "function make(){ let n = 0; return { next(){ return ++n }, get(){ return n } } }\nexport function run(){ const a = make(), b = make(); a.next(); if (b.get() === 0) db.insert(1) }",
    ),
    case(
        "a static method calls static methods",
        "db.write",
        ONE,
        "export class A { static run(){ this.save() } static save(){ db.insert(1) } save(){} }",
    ),
    case(
        "a class property is state of the module",
        "mutation.assign",
        ONE,
        "class Config { static rate = 1 }\nexport function run(){ Config.rate = 2 }",
    ),
    case(
        "a class made by the call is not",
        "mutation.assign",
        None,
        "export function run(){ class Config { static rate = 1 }; Config.rate = 2 }",
    ),
    case(
        "a loop whose condition the body changes",
        "db.write",
        ONE,
        "export function run(){ const o = {active: true}; while (o.active) { o.active = false } db.insert(1) }",
    ),
    case(
        "an endless loop",
        "db.write",
        None,
        "export function run(){ while (true) { bus.emit(1) } db.insert(1) }",
    ),
    case(
        "an endless loop with a break",
        "db.write",
        ONE,
        "export function run(x){ for (;;) { if (x()) break } db.insert(1) }",
    ),
    case(
        "an endless loop that a label ends",
        "db.write",
        ONE,
        "export function run(x){ out: while (true) { for (const y of x) { if (y) break out } } db.insert(1) }",
    ),
    case(
        "a break of the inner loop only",
        "db.write",
        None,
        "export function run(x){ while (true) { for (const y of x) { if (y) break } } db.insert(1) }",
    ),
    case(
        "a later round sees what an earlier one has changed",
        "db.write",
        ANY,
        "export function run(xs: number[]){ const s = {seen: false}; for (const x of xs) { if (s.seen) db.insert(x); s.seen = true } }",
    ),
    case(
        "and so does the callback of an iterator",
        "db.write",
        ANY,
        "export function run(xs: number[]){ const s = {seen: false}; xs.forEach(x => { if (s.seen) db.insert(x); s.seen = true }) }",
    ),
    case(
        "a timer sees later writes to a variable",
        "db.write",
        MAYBE,
        "export function run(){ let on = false; setTimeout(() => { if (on) db.insert(1) }, 1); on = true }",
    ),
    case(
        "and to an object",
        "db.write",
        MAYBE,
        "export function run(){ const s = {on: false}; setTimeout(() => { if (s.on) db.insert(1) }, 1); s.on = true }",
    ),
    case(
        "do runs its body once at least",
        "db.write",
        Some((1, None)),
        "export function run(x){ do { db.insert(1) } while (x()) }",
    ),
    case(
        "continue in a do loop still tests the condition",
        "event",
        Some((1, None)),
        "export function run(x){ do { if (x) continue; db.insert(1) } while (bus.emit(1)) }",
    ),
    case(
        "the receiver of an optional call runs once",
        "db.write",
        ONE,
        "export function run(){ const s = {n: 0}; const f = () => { db.insert(1); return globalThis.x as any }; f()?.toString() }",
    ),
    case(
        "and changes state once",
        "db.write",
        ONE,
        "export function run(){ let n = 0; (n += 1)?.toString(); if (n === 1) db.insert(1) }",
    ),
    case(
        "an ignored optional result still calls the rest of the chain",
        "event",
        MAYBE,
        "export function run(a){ a.b?.c(bus.emit(1)).d() }",
    ),
    case(
        "a failed read ends in the handler",
        "db.write",
        MAYBE,
        "export function run(o){ try { return o.x } catch {} db.insert(1) }",
    ),
    case(
        "a labeled block goes on behind its end",
        "db.write",
        ONE,
        "export function run(){ done: { break done } db.insert(1) }",
    ),
    case(
        "and only there",
        "event",
        None,
        "export function run(){ done: { break done; bus.emit(1) } db.insert(1) }",
    ),
    case(
        "continue with a label leaves the inner loop",
        "db.write",
        ANY,
        "export function run(xs: any[]){ all: for (const x of xs) { for (const y of x) { continue all } db.insert(1) } }",
    ),
    case(
        "a switch inside a loop",
        "event",
        ONE,
        "export function run(xs: any[], k: string){ for (const x of xs) { switch (k) { case 'a': continue; default: break } } bus.emit(1) }",
    ),
    case(
        "a finally block that returns",
        "db.write",
        None,
        "export function run(){ try { throw Error() } finally { return } db.insert(1) }",
    ),
    case(
        "a handler that throws again keeps the block certain",
        "db.write",
        ONE,
        "export async function run(o){ try { await fetch('/x'); db.insert(1) } catch (e) { console.log(e); throw e } }",
    ),
    case(
        "an awaited choice of a call that rejects",
        "db.write",
        None,
        "async function fail(){ throw Error() }\nasync function ok(){}\nexport async function run(){ await (true ? fail() : ok()); db.insert(1) }",
    ),
    case(
        "both sides of an unknown choice reject",
        "db.write",
        None,
        "async function fail(){ throw Error() }\nexport async function run(x){ await (x ? fail() : fail()); db.insert(1) }",
    ),
    case(
        "the last value of a sequence is awaited",
        "db.write",
        None,
        "async function fail(){ throw Error() }\nexport async function run(){ await (0, fail()); db.insert(1) }",
    ),
    case(
        "the right side of a logical expression is awaited",
        "db.write",
        None,
        "async function fail(){ throw Error() }\nexport async function run(){ await (true && fail()); db.insert(1) }",
    ),
    case(
        "either of two built-in functions",
        "random",
        MAYBE,
        "export function run(flag){ const f = flag ? Date.now : Math.random; return f() }",
    ),
    case(
        "bind replaces the object a method was read from",
        "db.write",
        ONE,
        "const o = {on: false, save(){ if (this.on) db.insert(1) }}\nexport function run(){ o.save.bind({on: true})() }",
    ),
    case(
        "call does as well",
        "db.write",
        ONE,
        "const o = {on: false, save(){ if (this.on) db.insert(1) }}\nexport function run(){ o.save.call({on: true}) }",
    ),
    case(
        "but not after bind",
        "db.write",
        None,
        "function save(){ if (this.on) db.insert(1) }\nexport function run(){ save.bind({on: false}).call({on: true}) }",
    ),
    case(
        "rest runs the getters it copies",
        "db.write",
        ONE,
        "export function run(){ const {...copy} = {get value(){ db.insert(1); return 1 }}; return copy }",
    ),
    case(
        "but not those that were taken before",
        "db.write",
        ONE,
        "export function run(){ const {value, ...copy} = {get value(){ db.insert(1); return 1 }}; return copy }",
    ),
    case(
        "rest in an assignment",
        "db.write",
        ONE,
        "export function run(){ let copy; ({...copy} = {get value(){ db.insert(1); return 1 }}); return copy }",
    ),
    case(
        "a list of values runs getters",
        "db.write",
        ONE,
        "export function run(){ return Object.values({get value(){ db.insert(1); return 1 }}) }",
    ),
    case(
        "a list of keys does not",
        "db.write",
        None,
        "export function run(){ return Object.keys({get value(){ db.insert(1); return 1 }}) }",
    ),
    case(
        "a copy runs getters and setters",
        "event",
        MAYBE,
        "export function run(){ Object.assign({set value(v){ bus.emit(v) }}, {value: 1}) }",
    ),
    case(
        "a rejected promise of allSettled skips its callback",
        "db.write",
        MAYBE,
        "export async function run(p){ await Promise.allSettled([p.then(() => db.insert(1))]) }",
    ),
    case(
        "a failure in allSettled skips the rest of its call",
        "db.write",
        MAYBE,
        "async function save(){ await fetch('/x'); db.insert(1) }\nexport async function run(){ await Promise.allSettled([save()]) }",
    ),
    case(
        "an optional read can be absent",
        "event",
        MAYBE,
        "export function run(flag){ const o = flag ? {enabled: true} : null; if (o?.enabled) db.insert(1); else bus.emit(1) }",
    ),
    case(
        "an optional link ends the whole chain",
        "db.write",
        ONE,
        "export function run(){ const o: any = null; const x = o?.a.b.c; db.insert(1); return x }",
    ),
    case(
        "a read of null ends the call",
        "db.write",
        None,
        "export function run(){ const o: any = null; o.value; db.insert(1) }",
    ),
    case(
        "a replaced function of the module",
        "db.write",
        ANY,
        "function save(){}
export function run(){ save = () => db.insert(1); save() }",
    ),
    case(
        "a function that other code replaces",
        "dispatch",
        MAYBE,
        "function save(){}
export function set(f){ save = f }
export function run(){ save() }",
    ),
    case(
        "a method alone has no receiver",
        "db.write",
        MAYBE,
        "export function run(){ const o = {on: true, save(){ if (this?.on) db.insert(1) }}; const save = o.save; save() }",
    ),
    case(
        "a rejected promise",
        "db.write",
        None,
        "export async function run(){ await Promise.reject(new Error()); db.insert(1) }",
    ),
    case(
        "a rejected promise that nobody awaits",
        "db.write",
        ONE,
        "export async function run(){ Promise.reject(new Error()); db.insert(1) }",
    ),
    case(
        "a callback of finally that throws",
        "db.write",
        None,
        "export async function run(p){ await p.finally(() => { throw Error() }); db.insert(1) }",
    ),
    case(
        "a handler that throws only runs after a rejection",
        "db.write",
        ONE,
        "export async function run(p){ await p.catch(() => { throw Error() }); db.insert(1) }",
    ),
    case(
        "the base of a class is evaluated",
        "db.write",
        ONE,
        "function base(){ db.insert(1); return class {} }
export function run(){ class Derived extends base() {} }",
    ),
    case(
        "delete evaluates a call",
        "network",
        ONE,
        "export function run(){ delete (fetch('/x') as any) }",
    ),
    case(
        "Date without new reads the clock",
        "time",
        ONE,
        "export function run(){ return Date(0) }",
    ),
    case(
        "new Date with a value does not",
        "time",
        None,
        "export function run(){ return new Date(0) }",
    ),
    case(
        "a failure in all reaches the caller",
        "db.write",
        ONE,
        "async function save(){ await fetch('/x'); db.insert(1) }\nexport async function run(){ await Promise.all([save()]) }",
    ),
];

#[test]
fn state_and_order_follow_the_language() {
    check(CASES);
}

#[test]
fn promise_lists_start_every_call_before_any_goes_on() {
    let (v, kinds) = steps(
        "async function a(){ await 0; db.insert(1) }\nasync function b(){ bus.emit(1) }\nexport async function run(){ await Promise.all([a(), b()]) }",
        "retry",
    );
    assert_eq!(kinds, ["event", "db.write"], "{v}");
    // Which of two suspended calls goes on first is open.
    let (v, _) = steps(
        "async function a(){ await fetch('/a'); db.insert(1) }\nasync function b(){ await 0; await fetch('/b') }\nexport async function run(){ await Promise.all([a(), b()]) }",
        "retry",
    );
    let failures = v["after_failure"]["items"].as_array().unwrap();
    let b = failures.iter().find(|f| f["step"] == 3).unwrap();
    let insert = b["after"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "db.write");
    let insert = insert.unwrap();
    assert_eq!(
        (&insert["certain"], &insert["why"]),
        (&json!(false), &json!("same time")),
        "{v}"
    );
}

#[test]
fn a_try_block_does_not_catch_a_later_callback() {
    let caught = |body: &str| {
        let (v, _) = steps(
            &format!("export async function run(p){{ try {{ {body} }} catch {{}} }}"),
            "retry",
        );
        v["sequence"]["items"][0]["caught"] == true
    };
    assert!(caught("await p.then(() => { throw Error() })"));
    assert!(!caught("p.then(() => { throw Error() })"));
    assert!(!caught("Promise.reject(Error())"));
}

#[test]
fn a_failed_round_keeps_the_effects_of_earlier_rounds() {
    let (v, _) = steps(
        "export async function run(xs: number[]){ for (const x of xs) { await fetch('/x'); await db.insert(x) } }",
        "retry",
    );
    let first = &v["after_failure"]["items"][0];
    assert_eq!(first["step"], 1, "{v}");
    assert!(first["after"].to_string().contains("earlier round"), "{v}");
}

#[test]
fn a_key_depends_on_what_chose_it() {
    let repeat = |body: &str| {
        let (v, _) = steps(
            &format!("function pick(){{ if (Math.random() < 0.5) return 'a'; return 'b' }}\nexport async function run(id: string, on: boolean){{ {body}; await fetch('/x', {{ method: 'POST', headers: {{ 'idempotency-key': String(k) }} }}) }}"),
            "retry",
        );
        v["protection"]["idempotency_keys"][0]["repeat"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for body in [
        "const k = Math.random() < 0.5 ? 'a' : 'b'",
        "let k = 'a'; if (Math.random() < 0.5) k = 'b'",
        "let k = 'a'; if (Math.random() < 0.5) { k = 'b' } else { k = 'c' }",
        "const k = pick()",
        "const s = {k: 'a'}; if (Math.random() < 0.5) s.k = 'b'; const k = s.k",
        "let k = 'a'; for (const x of [1]) { if (Math.random() < 0.5) continue; k = 'b' }",
        "let k = 'a'; const set = () => { k = 'b' }; if (Math.random() < 0.5) set()",
    ] {
        assert!(repeat(body).contains("can send another"), "{body}");
    }
    assert!(
        !repeat("let k = 'a'; try { await fetch('/y') } catch { k = 'b' }")
            .contains("for equal arguments")
    );
    assert!(repeat("const k = on ? id : 'b'").contains("for equal arguments"));
    assert!(
        repeat("if (Math.random() < 0.5) console.log(1); const k = id")
            .contains("for equal arguments")
    );
}

#[test]
fn a_later_read_does_not_hide_an_older_one() {
    let (v, _) = steps(
        "let n = 0\nexport async function run(){ const old = n; await fetch('/x'); console.log(n); n = old + 1 }",
        "retry",
    );
    let row = &v["state_across_await"][0];
    assert!(
        row["read"]["column"].as_u64() < row["read_again"]["column"].as_u64(),
        "{v}"
    );
}

#[test]
fn requests_keep_their_method() {
    let method = |args: &str| {
        let (v, _) = steps(
            &format!("export function run(url, o){{ fetch({args}) }}"),
            "retry",
        );
        let row = &v["sequence"]["items"][0];
        format!(
            "{} {}",
            row["method"].as_str().unwrap(),
            row["url"].as_str().unwrap_or("-")
        )
    };
    for (args, expected) in [
        ("new Request('/charge', {method: 'POST'})", "POST /charge"),
        ("new Request('/charge')", "GET /charge"),
        (
            "new Request(new Request('/charge', {method: 'POST'}))",
            "POST /charge",
        ),
        (
            "new Request('/charge', {method: 'POST'}), {method: 'PUT'}",
            "PUT /charge",
        ),
        ("new Request('/charge', o)", "unknown -"),
        ("'/x'", "GET /x"),
        ("'/x', {method: o.method}", "unknown /x"),
        ("`/x/${o.id}`", "GET -"),
        ("url", "unknown -"),
    ] {
        assert_eq!(method(args), expected, "{args}");
    }
}

#[test]
fn assigned_members_have_uses() {
    let uses = |source: &str| {
        let s = Sandbox::new();
        s.write("a.ts", source);
        let flags = ["--from", "a.ts", "--select", "uses"];
        s.query_with(&s.root, "inspect", "go", &flags)
    };
    let v = uses("export const box: any = {}\nbox.go = function(){ db.insert(1) }\nexport function call(){ box.go() }\n");
    let found = v["uses"]["items"].as_array().unwrap();
    assert!(
        found
            .iter()
            .any(|u| u["line"] == 3 && u["access"] == "call"),
        "{v}"
    );
    // Without a name for the object the list cannot be complete.
    let v = uses("export function Box(){}\nBox.prototype.go = function(){ db.insert(1) }\n");
    assert_eq!(v["uses"]["more"], true, "{v}");
}

#[test]
fn effects_belong_to_the_selected_method_in_any_language() {
    let s = Sandbox::new();
    s.write(
        "a.py",
        "class A:\n    def save(self):\n        return 1\n\nclass B:\n    def save(self):\n        raise ValueError()\n",
    );
    let flags = ["--from", "a.py", "--line", "6", "--select", "effects"];
    let v = s.query_with(&s.root, "inspect", "save", &flags);
    assert!(!v.to_string().contains("ambiguous"), "{v}");
    assert!(v["effects"].to_string().contains("error"), "{v}");
}

#[test]
fn comparison_keeps_the_text_of_the_code() {
    let s = Sandbox::new();
    let save = |source: &str| {
        s.write("a.ts", source);
        let q = json!({"op":"inspect","name":"run","file":"a.ts","save_result":true});
        super::edit::mcp(&s, q, false)["handle"].clone()
    };
    let compare = |id: Value| super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    let url = |at: &str| {
        format!("const URL = '/at/{at}'\nexport function run(){{ return fetch(URL) }}\n")
    };
    let id = save(&url("12:30:00"));
    s.write("a.ts", &url("12:45:00"));
    let v = compare(id);
    assert!(
        v["changed"]["sequence"].to_string().contains("12:45:00"),
        "{v}"
    );
    // A contract is a fact too, although no line of code has changed.
    let id = save("export function run(){ return fetch('/x') }\n");
    s.write(".astlynx.json", r#"{"contracts":{"run":{"purity":true}}}"#);
    let v = compare(id);
    assert!(v["changed"]["properties"].is_object(), "{v}");
}

#[test]
fn long_texts_are_not_copied_for_every_argument() {
    let calls = "use(TEXT, TEXT, TEXT, TEXT, TEXT, TEXT, TEXT, TEXT);\n".repeat(400);
    let (v, _) = steps(
        &format!(
            "const TEXT = '{}'\nfunction use(...all){{}}\nexport function run(){{ {calls} }}",
            "x".repeat(300_000)
        ),
        "retry",
    );
    assert_eq!(v["status"], "resolved", "{v}");
}
