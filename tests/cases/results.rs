//! What built-ins, promises and classes hand on to the code behind them.
use super::evidence::{inspect, kind};
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "one of two values ends the process",
        "db.write",
        ONE,
        "export function run(flag){ const stop = flag ? process.exit : () => {}; stop(0); db.insert(1) }",
    ),
    case(
        "an item of a for await loop has a then method",
        "db.write",
        Some((1, None)),
        "export async function run(){ for await (const x of [{ then(ok){ db.insert(1); ok(false) } }]) { if (!x) bus.emit(1) } }",
    ),
    case(
        "and its value decides",
        "event",
        Some((1, None)),
        "export async function run(){ for await (const x of [{ then(ok){ db.insert(1); ok(false) } }]) { if (!x) bus.emit(1) } }",
    ),
    case(
        "a class behind an interface has a getter",
        "db.write",
        MAYBE,
        "interface Store { readonly count: number }\nexport class Real implements Store { get count(){ db.insert(1); return 1 } }\nexport function run(store: Store){ return store.count }",
    ),
    case(
        "or a setter",
        "db.write",
        MAYBE,
        "interface Store { count: number }\nexport class Real implements Store { set count(x){ db.insert(x) } }\nexport function run(store: Store){ store.count = 1 }",
    ),
    case(
        "an object with a length has getters",
        "db.write",
        ONE,
        "export function run(){ Array.from({ length: 1, get 0(){ db.insert(1); return 1 } }) }",
    ),
    case(
        "which can throw",
        "db.write",
        None,
        "export function run(){ Array.from({ get length(){ throw 1 } } as any); db.insert(1) }",
    ),
    case(
        "headers run getters",
        "db.write",
        ONE,
        "export function run(){ new Headers({ get token(){ db.insert(1); return 'x' } }) }",
    ),
    case(
        "which can throw as well",
        "db.write",
        None,
        "export function run(){ new Headers({ get token(){ throw 1 } }); db.insert(1) }",
    ),
    case(
        "the first promise that fulfills has the value",
        "db.write",
        ONE,
        "export async function run(){ const save = await Promise.any([Promise.resolve(() => db.insert(1))]); save() }",
    ),
    case(
        "a list of outcomes keeps the values",
        "db.write",
        ONE,
        "export async function run(){ const [one] = await Promise.allSettled([Promise.resolve(() => db.insert(1))]); if (one.status === 'fulfilled') one.value() }",
    ),
    case(
        "and the reasons",
        "db.write",
        ONE,
        "export async function run(){ const [one] = await Promise.allSettled([Promise.reject(() => db.insert(1))]); one.reason() }",
    ),
    case(
        "a handler gets the reason",
        "db.write",
        ONE,
        "export async function run(){ await Promise.reject(() => db.insert(1)).catch(save => save()) }",
    ),
    case(
        "also through a promise in between",
        "db.write",
        ONE,
        "export async function run(){ await Promise.reject(() => db.insert(1)).then(x => x).catch(save => save()) }",
    ),
    case(
        "an executor rejects with a reason",
        "db.write",
        ONE,
        "export async function run(){ await new Promise((ok, no) => no(() => db.insert(1))).catch(save => save()) }",
    ),
    case(
        "the reason of a rejected callback is not its result",
        "db.write",
        None,
        "export async function run(){ await Promise.resolve(1).then(() => { throw 1 }).then(() => db.insert(1)).catch(() => {}) }",
    ),
    case(
        "a promise that never settles loses the race",
        "db.write",
        None,
        "export async function run(){ await Promise.race([Promise.race([]), Promise.reject(1), 2]); db.insert(1) }",
    ),
    case(
        "null is no executor",
        "db.write",
        None,
        "export function run(){ new Promise(null as any); db.insert(1) }",
    ),
    case(
        "the first round returns",
        "db.write",
        None,
        "export function run(){ for (const x of [1, 2]) { if (x === 1) return }; db.insert(1) }",
    ),
    case(
        "a later round returns",
        "db.write",
        None,
        "export function run(){ for (const x of [1, 2]) { if (x === 2) return }; db.insert(1) }",
    ),
    case(
        "a round that breaks is the last one",
        "event",
        None,
        "export function run(){ for (const x of [1, 2]) { if (x === 1) break; bus.emit(x) }; db.insert(1) }",
    ),
    case(
        "and the code goes on",
        "db.write",
        ONE,
        "export function run(){ for (const x of [1, 2]) { if (x === 1) break; bus.emit(x) }; db.insert(1) }",
    ),
    case(
        "a skipped round is not the last one",
        "db.write",
        None,
        "export function run(){ for (const x of [1, 2]) { if (x === 1) continue; return }; db.insert(1) }",
    ),
    case(
        "an accumulator can be a function",
        "db.write",
        ANY,
        "export function run(){ [1].reduce((save, x) => { save(); return save }, () => db.insert(1)) }",
    ),
    case(
        "the second round gets the result of the first",
        "db.write",
        ANY,
        "export function run(){ [1, 2].reduce((save: any, x) => { save(); return () => db.insert(x) }, () => {}) }",
    ),
    case(
        "a third round gets the result of the second",
        "event",
        ANY,
        "export function run(){ [1, 2, 3].reduce((save: any, x) => save(), () => () => () => bus.emit(1)) }",
    ),
    case(
        "each round makes a list of its own",
        "db.write",
        None,
        "export function run(){ const lists: any[] = [1, 2].map(() => []); lists[0].push(() => db.insert(1)); lists[1].forEach(f => f()) }",
    ),
    case(
        "the callback of a typed array runs",
        "db.write",
        ANY,
        "export function run(){ Uint8Array.from([1], x => { db.insert(x); return x }) }",
    ),
    case(
        "an event target keeps its listeners",
        "db.write",
        ANY,
        "export function run(){ const t = new EventTarget(); t.addEventListener('x', () => db.insert(1)) }",
    ),
    case(
        "a frozen object refuses a write",
        "db.write",
        None,
        "export function run(){ (Object.freeze({ x: 1 }) as any).x = 2; db.insert(1) }",
    ),
    case(
        "a frozen list refuses an item",
        "db.write",
        None,
        "export function run(){ (Object.freeze([1]) as any).push(2); db.insert(1) }",
    ),
    case(
        "a frozen object keeps its properties",
        "db.write",
        None,
        "export function run(){ const o: any = Object.freeze({ x: 1 }); delete o.x; db.insert(1) }",
    ),
    case(
        "a frozen map still takes entries",
        "db.write",
        ONE,
        "export function run(){ Object.freeze(new Map()).set(1, 2); db.insert(1) }",
    ),
    case(
        "a list names the properties of a text",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ get x(){ throw 1 } }, ['y']); db.insert(1) }",
    ),
    case(
        "and reads those that it names",
        "db.write",
        None,
        "export function run(){ JSON.stringify({ get x(){ throw 1 } }, ['x']); db.insert(1) }",
    ),
    case(
        "an unknown replacer hides nothing",
        "db.write",
        ONE,
        "export function run(only){ JSON.stringify({ get x(){ throw 1 } }, only); db.insert(1) }",
    ),
    case(
        "a missing header is null",
        "db.write",
        ONE,
        "export function run(){ if (new Headers().get('x') === null) db.insert(1) }",
    ),
    case(
        "a deleted function is gone",
        "db.write",
        None,
        "class C { save = () => db.insert(1) }\nexport function run(){ const c: any = new C(); delete c.save; c.save?.() }",
    ),
    case(
        "null replaces a function",
        "db.write",
        None,
        "class C { save: any = () => db.insert(1) }\nexport function run(){ const c = new C(); c.save = null; c.save?.() }",
    ),
    case(
        "one of the values is no function",
        "db.write",
        MAYBE,
        "export function run(a){ const save: any = a ? () => {} : null; try { save(); db.insert(1) } catch {} }",
    ),
    case(
        "a deleted field shows the method behind it",
        "db.write",
        ONE,
        "class C { save(){ db.insert(1) } }\nexport function run(){ const c: any = new C(); c.save = () => {}; delete c.save; c.save() }",
    ),
    case(
        "or the one of its base, which is not followed",
        "dispatch",
        MAYBE,
        "class B { save(){ db.insert(1) } }\nclass C extends B { save = () => {} }\nexport function run(){ const c: any = new C(); delete c.save; c.save() }",
    ),
    case(
        "the last definition of a method counts",
        "db.write",
        ONE,
        "class C { save(){} save(){ db.insert(1) } }\nexport function run(){ new C().save() }",
    ),
    case(
        "a method replaces an accessor",
        "db.write",
        ONE,
        "class C { get save(): any { return () => {} } save(){ db.insert(1) } }\nexport function run(){ new C().save() }",
    ),
    case(
        "a setter has a getter next to it",
        "db.write",
        ONE,
        "class C { set x(v){ } get x(){ db.insert(1); return 1 } }\nexport function run(){ return new C().x }",
    ),
    case(
        "another name of Reflect.construct",
        "db.write",
        ONE,
        "class C { x = db.insert(1) }\nexport function run(){ const make = Reflect.construct; make(C, []) }",
    ),
    case(
        "a promise is an object to a plain loop",
        "network",
        Some((1, None)),
        "export function run(){ for (const p of [Promise.resolve(false)]) { if (p) fetch('/write') } }",
    ),
    case(
        "the promise of an async function settles later",
        "db.write",
        ONE,
        "async function later(){ return Promise.reject(1) }\nexport async function run(){ await Promise.race([later(), 42]); db.insert(1) }",
    ),
    case(
        "a round that may leave does not hide the next item",
        "network",
        Some((0, None)),
        "export async function run(flag){ try { for await (const x of [1, { then(ok){ fetch('/write'); ok(2) } }]) { if (flag) break } } catch {} }",
    ),
    case(
        "a getter alone refuses a write",
        "db.write",
        None,
        "export function run(){ const o: any = { get x(){ return 1 } }; o.x = 2; db.insert(1) }",
    ),
    case(
        "also in a class",
        "db.write",
        None,
        "class C { get x(){ return 1 } }\nexport function run(){ const c: any = new C(); c.x = 2; db.insert(1) }",
    ),
    case(
        "a reducer gets its list",
        "db.write",
        Some((0, None)),
        "export function run(){ [() => db.insert(1)].reduce((acc: any, value, index, array) => array[0](), 0) }",
    ),
    case(
        "and the position",
        "db.write",
        None,
        "export function run(){ [1].reduce((acc: any, value, index) => { if (index) db.insert(1); return acc }, 0) }",
    ),
    case(
        "which starts behind the first item without a start value",
        "db.write",
        Some((0, None)),
        "export function run(){ [1, 2].reduce((acc: any, value, index) => { if (index === 1) db.insert(1); return acc }) }",
    ),
    case(
        "atomic numbers belong to the caller",
        "mutation.array",
        ONE,
        "export function run(view){ Atomics.store(view, 0, 1) }",
    ),
    case(
        "freezing changes the object of the caller",
        "mutation.assign",
        ONE,
        "export function run(o){ Object.freeze(o) }",
    ),
    case(
        "a typed buffer can be filled",
        "mutation.array",
        ONE,
        "export function run(bytes: Uint8Array){ bytes.fill(0) }",
    ),
];

#[test]
fn built_ins_hand_on_what_they_get() {
    check(CASES);
}

fn repeated(code: &str) -> String {
    let (v, _) = steps(code, "retry");
    let rows = v["sequence"]["items"].as_array().unwrap();
    let sent = rows.iter().find(|r| r["kind"] == "network").unwrap();
    sent["identity"]["repeat"].as_str().unwrap_or("").into()
}

#[test]
fn a_key_depends_on_everything_that_makes_it() {
    let other = |code: &str| {
        let found = repeated(code);
        assert!(found.contains("can send another key"), "{code}: {found}");
    };
    other("export async function run(){ const key = await (Math.random() < 0.5 ? Promise.resolve('a') : Promise.resolve('b')); return fetch('/pay', { headers: { 'Idempotency-Key': key } }) }");
    other("export function run(){ return fetch('/pay', { headers: new Headers([['Idempotency-Key', crypto.randomUUID()], ['idempotency-key', 'fixed']]) }) }");
    other("export function run(){ return fetch('/pay', { headers: new Headers({ 'Idempotency-Key': crypto.randomUUID(), 'idempotency-key': 'fixed' }) }) }");
    other("import { randomFillSync as fill } from 'node:crypto'\nexport function run(){ const bytes = new Uint8Array(16); fill(bytes); return fetch('/pay', { headers: { 'Idempotency-Key': bytes.join('-') } }) }");
    other("export function run(){ const bytes = Uint8Array.from([1, 2]); crypto.getRandomValues(bytes); return fetch('/pay', { headers: { 'Idempotency-Key': bytes.join('-') } }) }");
    other("export function run(){ const bytes = Uint8Array.from([1], () => Math.random() * 9); return fetch('/pay', { headers: { 'Idempotency-Key': bytes.join('-') } }) }");
    let race = repeated("export async function run(){ const key = await Promise.race([a(), b()]); return fetch('/pay', { headers: { 'Idempotency-Key': key } }) }");
    assert!(!race.contains("same key for"), "{race}");
}

#[test]
fn a_list_of_outcomes_handles_every_failure() {
    let (v, _) = steps(
        "export async function run(){ const all: any[] = []; all.push(Promise.reject(1)); await Promise.allSettled(all); db.insert(1) }",
        "retry",
    );
    let rows = v["sequence"]["items"].as_array().unwrap();
    let error = rows.iter().find(|r| r["kind"] == "error").unwrap();
    assert_eq!(error["caught"], true, "{v}");
}

#[test]
fn a_signature_leads_to_its_own_implementation() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export class Store {\n  save(x: number): void\n  save(x: any){ db.insert(x) }\n  static save(x: number): void\n  static save(x: any){ bus.emit(x) }\n}\n",
    );
    for (line, own, other) in [("2", "db.write", "event"), ("4", "event", "db.write")] {
        let flags = ["--from", "a.ts", "--line", line, "--intent", "retry"];
        let v = inspect(&s, "save", &flags);
        assert!(!kind(&v, own).is_null(), "{line}: {v}");
        assert!(kind(&v, other).is_null(), "{line}: {v}");
    }
}

#[test]
fn a_module_can_be_a_function() {
    let s = Sandbox::new();
    s.write("a.js", "module.exports = () => db.insert(1)\n");
    s.write(
        "b.js",
        "module.exports = () => db.insert(1)\nmodule.exports.load = () => bus.emit(1)\n",
    );
    s.write(
        "c.js",
        "module.exports = { save() {}, ...{ save() { db.insert(1) } } }\n",
    );
    s.write(
        "d.js",
        "exports.a = () => require('./a')()\nexports.b = () => require('./b')()\nexports.load = () => require('./b').load()\nexports.c = () => require('./c').save()\n",
    );
    s.write("e.ts", "import { a, b, load, c } from './d'\nexport function a1(){ a() }\nexport function b1(){ b() }\nexport function b2(){ load() }\nexport function c1(){ c() }\n");
    let runs = |name: &str, effect: &str| {
        let v = inspect(&s, name, &["--from", "e.ts", "--intent", "retry"]);
        let open = !kind(&v, "dispatch").is_null();
        (kind(&v, effect)["at_least"].as_u64(), open)
    };
    assert_eq!(runs("a1", "db.write"), (Some(1), false));
    assert_eq!(runs("b1", "db.write"), (Some(1), false));
    assert_eq!(runs("b2", "event"), (Some(1), false));
    assert_eq!(runs("c1", "db.write"), (None, true));
}

#[test]
fn a_script_ignores_a_refused_write() {
    let s = Sandbox::new();
    s.write(
        "a.js",
        "exports.run = function run(){ const o = Object.freeze({ x: 1 }); o.x = 2; db.insert(o.x) }\n",
    );
    let v = inspect(&s, "run", &["--from", "a.js", "--intent", "retry"]);
    assert_eq!(kind(&v, "db.write")["at_least"], 1, "{v}");
}

#[test]
fn a_function_can_be_strict_in_a_script() {
    let s = Sandbox::new();
    s.write(
        "a.js",
        "exports.run = function run(){ 'use strict'; const o = Object.freeze({ x: 1 }); o.x = 2; db.insert(o.x) }\nclass C { go(){ const o = Object.freeze({ x: 1 }); o.x = 2; db.insert(o.x) } }\nexports.C = C\n",
    );
    for name in ["run", "go"] {
        let v = inspect(&s, name, &["--from", "a.js", "--intent", "retry"]);
        assert!(kind(&v, "db.write").is_null(), "{v}");
    }
}

#[test]
fn an_object_with_two_names_is_not_stable() {
    let stable = |code: &str| {
        let (v, _) = steps(code, "cache");
        v["inputs"]["items"][0]["stable"].to_string()
    };
    let shared = "const original = { rate: 1 }\nconst alias = original\nexport function set(){ original.rate++ }\nexport function run(){ return alias.rate }";
    assert_eq!(stable(shared), "\"unknown\"");
    let own = "const rates = { rate: 1 }\nexport function run(){ return rates.rate }";
    assert_eq!(stable(own), "\"yes\"");
}

#[test]
fn an_attribute_can_hold_an_element() {
    let s = Sandbox::new();
    s.write(
        "a.tsx",
        "export function run(){ return <Panel icon=<Icon src={fetch('/icon')} /> title=<>{db.insert(1)}</> /> }\n",
    );
    let v = inspect(&s, "run", &["--from", "a.tsx", "--intent", "retry"]);
    assert!(!kind(&v, "network").is_null(), "{v}");
    assert!(!kind(&v, "db.write").is_null(), "{v}");
}

#[test]
fn objects_of_every_round_stay_bounded() {
    let mut body = String::from("const o0 = {}; ");
    for i in 1..8 {
        let parts: String = (0..10).map(|p| format!("p{p}: o{}, ", i - 1)).collect();
        body.push_str(&format!("const o{i} = {{ {parts} }}; "));
    }
    let code = format!(
        "export function run(){{ const all: any[] = [1, 2].map(() => {{ {body} return o7 }}); all[1].p0.p0.x = 1; if (all[1].p1.p1.x) db.insert(1) }}"
    );
    let (v, _) = steps(&code, "retry");
    assert_eq!(kind(&v, "db.write")["at_least"], 1, "{v}");
}

#[test]
fn repeated_calls_of_repeated_calls_end() {
    let mut code = String::from("function f0(x){ if (x) db.insert(1) }\n");
    for i in 1..9 {
        let calls = format!("f{}(1); ", i - 1).repeat(300);
        code.push_str(&format!("function f{i}(){{ {calls} }}\n"));
    }
    code.push_str("export function run(){ f8() }");
    let (v, _) = steps(&code, "retry");
    assert_eq!(v["truncated"], true, "{v}");
}
