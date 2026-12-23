//! Identity and contents of objects: receivers, instances, accessors, copies
//! and promises that settle elsewhere.
use super::evidence::{inspect, kind};
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a receiver is no argument",
        "db.write",
        ONE,
        "function save(on?){ if (on) db.insert(1) }\nexport function run(){ save.call(true); save(true) }",
    ),
    case(
        "and an argument is no receiver",
        "db.write",
        ONE,
        "function save(on?){ if (on) db.insert(1) }\nexport function run(){ save(true); save.call(true) }",
    ),
    case(
        "an absent object ends the chain before its method",
        "db.write",
        ONE,
        "export function run(){ const o: any = null; o?.save?.(); db.insert(1) }",
    ),
    case(
        "and before the key of the method",
        "db.write",
        None,
        "export function run(){ const o: any = null; o?.[db.insert(1)]?.() }",
    ),
    case(
        "a getter behind an optional link runs once",
        "db.write",
        MAYBE,
        "class C { get save(){ db.insert(1); return () => 1 } }\nexport function run(c?: C){ c?.save?.() }",
    ),
    case(
        "an optional call keeps its receiver inside of a chain",
        "db.write",
        ONE,
        "const o = { store(){ db.insert(1); return {} }, save(){ return this.store() } }\nexport function run(){ return o.save?.().value }",
    ),
    case(
        "one of two instances has another method",
        "db.write",
        MAYBE,
        "class C { save(){} }\nexport function run(flag){ const a = new C(), b = new C(); b.save = () => db.insert(1); (flag ? a : b).save() }",
    ),
    case(
        "two instances of a class with the same code",
        "db.write",
        ONE,
        "class C { save(){ db.insert(1) } }\nexport function run(flag){ const a = new C(), b = new C(); (flag ? a : b).save() }",
    ),
    case(
        "the function that a getter of one object returns",
        "db.write",
        MAYBE,
        "class A { get save(){ return () => db.insert(1) } }\nclass B { save(){} }\nexport function run(flag){ (flag ? new A() : new B()).save() }",
    ),
    case(
        "the getter itself runs once",
        "event",
        MAYBE,
        "class A { get save(){ bus.emit(1); return () => 1 } }\nclass B { save(){} }\nexport function run(flag){ (flag ? new A() : new B()).save() }",
    ),
    case(
        "options of a request have getters",
        "db.write",
        ONE,
        "export function run(){ return fetch('/pay', { get method(){ db.insert(1); return 'POST' } }) }",
    ),
    case(
        "and one that throws stops the request",
        "network",
        None,
        "export function run(){ return fetch('/pay', { get method(){ throw new Error() } }) }",
    ),
    case(
        "nobody reads other properties of the options",
        "db.write",
        None,
        "export function run(){ return fetch('/pay', { get other(){ db.insert(1); return 1 } }) }",
    ),
    case(
        "a finalizer of a promise gets nothing",
        "db.write",
        ONE,
        "export async function run(){ await Promise.resolve(true).finally((x = false) => { if (!x) db.insert(1) }) }",
    ),
    case(
        "a handler gets one value only",
        "db.write",
        ONE,
        "export async function run(){ await Promise.resolve(true).then((a, x = false) => { if (!x) db.insert(1) }) }",
    ),
    case(
        "a rejection that is caught skips the handler",
        "db.write",
        MAYBE,
        "export async function run(p: Promise<void>){ try { await p.then(() => db.insert(1)) } catch {} }",
    ),
    case(
        "also around the function that awaits",
        "db.write",
        MAYBE,
        "async function save(p: Promise<void>){ await p.then(() => db.insert(1)) }\nexport async function run(p: Promise<void>){ try { await save(p) } catch {} }",
    ),
    case(
        "a promise that never settles does not fail",
        "db.write",
        None,
        "export async function run(){ try { await Promise.race([]) } catch { db.insert(1) } }",
    ),
    case(
        "nor does the function that awaits it",
        "db.write",
        None,
        "async function hang(){ await Promise.race([]) }\nexport async function run(){ try { await hang() } catch { db.insert(1) } finally { db.insert(2) } }",
    ),
    case(
        "an endless loop does not fail either",
        "db.write",
        None,
        "function hang(){ while (true) {} }\nexport function run(){ try { hang() } catch { db.insert(1) } }",
    ),
    case(
        "unless something in it does",
        "db.write",
        ONE,
        "export async function run(poll){ try { while (true) { await poll() } } catch { db.insert(1) } }",
    ),
    case(
        "a spread may replace an accessor",
        "db.write",
        MAYBE,
        "export function run(extra){ const o = { get x(){ db.insert(1); return 1 }, ...extra }; return o.x }",
    ),
    case(
        "but not one that follows it",
        "db.write",
        ONE,
        "export function run(extra){ const o = { get x(){ return 1 }, ...extra, get x(){ db.insert(1); return 1 } }; return o.x }",
    ),
    case(
        "one that is there or not",
        "db.write",
        MAYBE,
        "export function run(on){ const o = { get x(){ db.insert(1); return 1 }, ...(on && { x: 2 }) }; return o.x }",
    ),
    case(
        "a constructor returns another object",
        "db.write",
        ONE,
        "class C { constructor(){ return { save(){ db.insert(1) } } as any } save(){} }\nexport function run(){ new C().save() }",
    ),
    case(
        "only sometimes",
        "db.write",
        MAYBE,
        "class C { constructor(on){ if (on) return { save(){ db.insert(1) } } as any } save(){} }\nexport function run(on){ new C(on).save() }",
    ),
    case(
        "or the one of the base class",
        "db.write",
        ONE,
        "class A { constructor(){ return { save(){ db.insert(1) } } as any } }\nclass C extends A { save(){} }\nexport function run(){ new C().save() }",
    ),
    case(
        "a returned number changes nothing",
        "db.write",
        ONE,
        "class C { constructor(){ return 1 as any } save(){ db.insert(1) } }\nexport function run(){ new C().save() }",
    ),
    case(
        "a function that makes objects",
        "db.write",
        ONE,
        "function C(this: any){ this.a = 1 }\nexport function run(){ const c = new (C as any)(); c.a; db.insert(1) }",
    ),
    case(
        "a field keeps its list",
        "db.write",
        ONE,
        "class C { callbacks: any[] = []; on(f){ this.callbacks.push(f) } fire(){ const [f] = this.callbacks; f() } }\nexport function run(){ const c = new C(); c.on(() => db.insert(1)); c.fire() }",
    ),
    case(
        "every item of it may run",
        "db.write",
        ANY,
        "class C { callbacks = [] }\nexport function run(){ const c = new C(); c.callbacks.push(() => db.insert(1)); c.callbacks.forEach(f => f()) }",
    ),
    case(
        "each instance has its own",
        "db.write",
        None,
        "class C { callbacks = [] }\nconst make = () => new C()\nexport function run(){ const a = make(), b = make(); a.callbacks.push(() => db.insert(1)); b.callbacks.forEach(f => f()) }",
    ),
    case(
        "a constructor fills a field",
        "db.write",
        ANY,
        "class C { all; constructor(f){ this.all = [f] } }\nexport function run(){ new C(() => db.insert(1)).all.forEach(f => f()) }",
    ),
    case(
        "an assignment elsewhere may bind the method or not",
        "db.write",
        MAYBE,
        "class C { save(){} go(){ this.save() } }\nexport function run(other){ other.go = () => {}; new C().go.call({ save(){ db.insert(1) } }) }",
    ),
    case(
        "a method that the constructor binds ignores another receiver",
        "db.write",
        None,
        "class C { constructor(){ this.go = this.go.bind(this) } save(){} go(){ this.save() } }\nexport function run(){ new C().go.call({ save(){ db.insert(1) } }) }",
    ),
    case(
        "arguments in a list",
        "db.write",
        ONE,
        "function invoke(f){ f() }\nexport function run(){ invoke.apply(null, [() => db.insert(1)]) }",
    ),
    case(
        "no list at all",
        "db.write",
        ONE,
        "function invoke(x = 1){ if (x === 1) db.insert(1) }\nexport function run(){ invoke.apply(null) }",
    ),
    case(
        "a list with a name",
        "db.write",
        ONE,
        "function invoke(a, f){ f() }\nexport function run(){ const all = [1, () => db.insert(1)]; invoke(...all) }",
    ),
    case(
        "copied methods",
        "db.write",
        ONE,
        "export function run(){ const o = Object.assign({}, { save(){ db.insert(1) } }); o.save() }",
    ),
    case(
        "the last copy wins",
        "db.write",
        None,
        "export function run(){ const o = Object.assign({}, { save(){ db.insert(1) } }, { save(){} }); o.save() }",
    ),
    case(
        "an instance gets them as well",
        "db.write",
        ONE,
        "class C { save(){} }\nexport function run(){ const c = new C(); Object.assign(c, { save(){ db.insert(1) } }); c.save() }",
    ),
    case(
        "a getter and a setter run in turn",
        "event",
        ONE,
        "export function run(){ let seen = 0; const to = { set b(v){ if (v === 2) bus.emit(1) } }; Object.assign(to, { get b(){ return 2 } }) }",
    ),
    case(
        "an empty list has nothing to start with",
        "db.write",
        None,
        "export function run(){ [].reduce((a, b) => a + b); db.insert(1) }",
    ),
    case(
        "from the right as well",
        "db.write",
        None,
        "export function run(){ [].reduceRight((a, b) => a + b); db.insert(1) }",
    ),
    case(
        "an explicit undefined is a start",
        "db.write",
        ONE,
        "export function run(){ [].reduce((a, b) => a + b, undefined); db.insert(1) }",
    ),
    case(
        "negative zero is printed without a sign",
        "db.write",
        ONE,
        "export function run(){ if (`${-0}` === '0') db.insert(1) }",
    ),
    case(
        "small and large numbers have an exponent",
        "db.write",
        ONE,
        "export function run(){ if (`${1e-7} ${1e21} ${123456789012345680000} ${0.5}` === '1e-7 1e+21 123456789012345680000 0.5') db.insert(1) }",
    ),
    case(
        "two decisions that start at the same place",
        "db.write",
        Some((0, Some(2))),
        "export function run(x){ if (x && check()) { } else db.insert(2) }\nfunction check(){ db.insert(1); return globalThis.flag }",
    ),
    case(
        "an inherited method of a literal",
        "db.write",
        MAYBE,
        "export function run(){ const o = { x: 1 }; if (o.hasOwnProperty('x')) db.insert(1) }",
    ),
    case(
        "a literal with a prototype of its own",
        "db.write",
        MAYBE,
        "const base = { ready: true }\nexport function run(){ const o = { __proto__: base }; if (o.ready) db.insert(1) }",
    ),
    case(
        "a generator that nobody iterates changes nothing",
        "db.write",
        MAYBE,
        "function* set(o){ o.ready = true }\nexport function run(){ const o = { ready: false }; set(o); if (!o.ready) db.insert(1) }",
    ),
    case(
        "a callback that throws for the first item",
        "db.write",
        None,
        "export function run(){ [1].forEach(() => { throw new Error() }); db.insert(1) }",
    ),
    case(
        "unless its list may be empty",
        "db.write",
        ONE,
        "export function run(list: number[]){ list.forEach(() => { throw new Error() }); db.insert(1) }",
    ),
    case(
        "sorting one item compares nothing",
        "db.write",
        ONE,
        "export function run(){ [1].sort(() => { throw new Error() }); db.insert(1) }",
    ),
    case(
        "both implementations throw",
        "db.write",
        None,
        "class Base { stop(){ throw new Error() }\n go(){ this.stop(); db.insert(1) } }\nclass Sub extends Base { stop(){ throw new Error() } }\nexport function run(b: Base){ b.go() }",
    ),
    case(
        "a list that never settles as a whole",
        "db.write",
        None,
        "export async function run(){ await Promise.allSettled([Promise.race([])]); db.insert(1) }",
    ),
    case(
        "settled results never reject",
        "db.write",
        None,
        "export function run(){ return Promise.allSettled([Promise.reject(1)]).catch(() => db.insert(1)) }",
    ),
    case(
        "one that fulfills is enough",
        "db.write",
        None,
        "export function run(){ return Promise.any([1, Promise.reject(1)]).catch(() => db.insert(1)) }",
    ),
    case(
        "nothing in an empty list",
        "db.write",
        None,
        "export function run(){ for (const x of []) db.insert(x) }",
    ),
    case(
        "an argument of a later callback is no callback",
        "db.write",
        None,
        "export function run(){ setTimeout(() => {}, 0, () => db.insert(1)) }",
    ),
    case(
        "unless the callback calls it",
        "db.write",
        MAYBE,
        "export function run(){ setTimeout((f) => f(), 0, () => db.insert(1)) }",
    ),
    case(
        "a list in a new array",
        "db.write",
        ONE,
        "export function run(){ const xs = new Array([false]); if (xs[0]) db.insert(1) }",
    ),
    case(
        "the items of a new array",
        "db.write",
        None,
        "export function run(){ const xs = new Array(1, false); if (xs[1]) db.insert(1) }",
    ),
    case(
        "no source is read for an absent target",
        "db.write",
        None,
        "export function run(){ Object.assign(null, { get x(){ return db.insert(1) } }) }",
    ),
    case(
        "and nothing follows it",
        "event",
        None,
        "export function run(){ Object.assign(null, {}); bus.emit(1) }",
    ),
    case(
        "absent values have no rest",
        "db.write",
        None,
        "export function run(){ let rest; ({ ...rest } = null); db.insert(1) }",
    ),
    case(
        "a function assigned to an instance is gone after a delete",
        "db.write",
        ONE,
        "class C { save(){ db.insert(1) } }\nexport function run(){ const c: any = new C(); c.save = () => {}; delete c.save; c.save() }",
    ),
    case(
        "a delete that may not happen keeps both",
        "db.write",
        MAYBE,
        "class C { save(){ db.insert(1) } }\nexport function run(flag){ const c: any = new C(); c.save = () => {}; if (flag) delete c.save; c.save() }",
    ),
    case(
        "a deleted field is absent",
        "db.write",
        None,
        "class C { on = true }\nexport function run(){ const c: any = new C(); delete c.on; if (c.on) db.insert(1) }",
    ),
    case(
        "a setter alone hides the getter of the base",
        "db.write",
        None,
        "class A { get x(){ return db.insert(1) } }\nclass B extends A { set x(v){} }\nexport function run(){ return new B().x }",
    ),
    case(
        "a getter alone hides the setter of the base",
        "db.write",
        None,
        "class A { set x(v){ db.insert(v) } }\nclass B extends A { get x(){ return 1 } }\nexport function run(){ (new B() as any).x = 1 }",
    ),
    case(
        "a static accessor hides the one of the base too",
        "db.write",
        None,
        "class A { static get x(){ return db.insert(1) } }\nclass B extends A { static set x(v){} }\nexport function run(){ return B.x }",
    ),
    case(
        "both accessors of one class",
        "db.write",
        ONE,
        "class A { set x(v){} get x(){ return db.insert(1) } }\nexport function run(){ return new A().x }",
    ),
    case(
        "one of two targets of a copy throws",
        "event",
        ONE,
        "class A { set x(v){ throw new Error() } }\nclass B { set x(v){ db.insert(v) } }\nexport function run(flag){ Object.assign(flag ? new A() : new B(), { x: 1 }); bus.emit(1) }",
    ),
    case(
        "and the other one still runs its setter",
        "db.write",
        MAYBE,
        "class A { set x(v){ throw new Error() } }\nclass B { set x(v){ db.insert(v) } }\nexport function run(flag){ Object.assign(flag ? new A() : new B(), { x: 1 }); bus.emit(1) }",
    ),
    case(
        "a copy runs static setters",
        "db.write",
        ONE,
        "class C { static set x(v){ db.insert(v) } }\nexport function run(){ Object.assign(C, { x: 1 }) }",
    ),
    case(
        "and inherited ones",
        "db.write",
        ONE,
        "class A { static set x(v){ db.insert(v) } }\nclass C extends A {}\nexport function run(){ Object.assign(C, { x: 1 }) }",
    ),
    case(
        "an unknown source can run any setter of a class",
        "db.write",
        MAYBE,
        "class C { set x(v){ db.insert(v) } }\nexport function run(from){ Object.assign(new C(), from) }",
    ),
    case(
        "a text includes the fields of an instance",
        "db.write",
        ONE,
        "class C { payload = { get x(){ db.insert(1); return 1 } } }\nexport function run(){ return JSON.stringify(new C()) }",
    ),
    case(
        "but not the private ones",
        "db.write",
        None,
        "class C { #payload = { get x(){ db.insert(1); return 1 } } }\nexport function run(){ return JSON.stringify(new C()) }",
    ),
    case(
        "an awaited loop unpacks the promises of a list",
        "db.write",
        Some((1, None)),
        "export async function run(){ for await (const x of [Promise.resolve(false)]) { if (!x) db.insert(1) } }",
    ),
    case(
        "and a rejected one never reaches the body",
        "db.write",
        None,
        "export async function run(){ for await (const x of [Promise.reject(1)]) db.insert(1) }",
    ),
    case(
        "a list with an item has a first round",
        "db.write",
        None,
        "export function run(){ for (const x of [1]) { return } db.insert(1) }",
    ),
    case(
        "one item is no reason to fold",
        "db.write",
        None,
        "export function run(){ [1].reduce((a, b) => db.insert(1)) }",
    ),
    case(
        "nor to compare",
        "db.write",
        None,
        "export function run(){ [1].sort(() => db.insert(1)) }",
    ),
    case(
        "undefined items are not compared",
        "db.write",
        None,
        "export function run(){ [undefined, 1].sort(() => db.insert(1)) }",
    ),
    case(
        "two items are",
        "db.write",
        ANY,
        "export function run(){ [2, 1].sort(() => db.insert(1)) }",
    ),
    case(
        "a hole has no round",
        "db.write",
        ONE,
        "export function run(){ [,].forEach(() => { throw new Error() }); db.insert(1) }",
    ),
    case(
        "but a loop sees it",
        "db.write",
        None,
        "export function run(){ for (const x of [,]) { if (x === undefined) return } db.insert(1) }",
    ),
    case(
        "default values of a generator run with the call",
        "db.write",
        ONE,
        "function* gen(x = db.insert(1)){ yield x }\nexport function run(){ gen() }",
    ),
    case(
        "and can end it",
        "db.write",
        None,
        "function fail(): any { throw new Error() }\nfunction* gen(x = fail()){ yield x }\nexport function run(){ gen(); db.insert(1) }",
    ),
    case(
        "the body of a generator ends nothing",
        "db.write",
        ONE,
        "function* gen(){ throw new Error() }\nexport function run(){ gen(); db.insert(1) }",
    ),
    case(
        "a boxed value is an object",
        "db.write",
        MAYBE,
        "export function run(){ if (new Boolean(false)) db.insert(1) }",
    ),
    case(
        "the rest of a list is a list",
        "db.write",
        ONE,
        "export function run(){ const [, ...xs]: any[] = [0, () => db.insert(1)]; xs[0]() }",
    ),
    case(
        "also in an assignment",
        "db.write",
        ONE,
        "export function run(){ let xs: any; [, ...xs] = [0, () => db.insert(1)]; xs[0]() }",
    ),
    case(
        "a function that a module can replace",
        "db.write",
        MAYBE,
        "let save = () => db.insert(1)\nexport function set(f){ save = f }\nexport function run(){ save() }",
    ),
];

#[test]
fn objects_keep_their_identity_and_contents() {
    check(CASES);
}

fn network(code: &str) -> Value {
    let (v, _) = steps(code, "retry");
    let rows = v["sequence"]["items"].as_array().unwrap();
    let row = rows.iter().find(|r| r["kind"] == "network");
    row.unwrap_or_else(|| panic!("{v}")).clone()
}

#[test]
fn only_headers_identify_a_platform_request() {
    let repeat = |code: &str| network(code)["identity"]["repeat"].to_string();
    let ignored = "export function run(){ return fetch('/pay', { method: 'POST', idempotencyKey: 'fixed', headers: { 'Idempotency-Key': crypto.randomUUID() } } as any) }";
    assert!(repeat(ignored).contains("can send another key"));
    let sent = "export function run(){ return fetch('/pay', { method: 'POST', idempotencyKey: crypto.randomUUID(), headers: { 'Idempotency-Key': 'fixed' } } as any) }";
    assert!(repeat(sent).contains("sends the same key"));
    let only = "export function run(){ return fetch('/pay', { method: 'POST', idempotencyKey: 'fixed' } as any) }";
    assert_eq!(network(only)["identity"], Value::Null);
    let both = "export function run(){ return fetch('/pay', { headers: { 'Idempotency-Key': 'a', 'idempotency-key': crypto.randomUUID() } }) }";
    // Both values are sent together.
    assert!(repeat(both).contains("can send another key"));
    let pairs = "export function run(){ return fetch('/pay', { headers: [['Idempotency-Key', crypto.randomUUID()]] }) }";
    assert!(repeat(pairs).contains("can send another key"));
    let getter = "export function run(){ return fetch('/pay', { get method(){ return 'POST' } }) }";
    assert_eq!(network(getter)["method"], "POST");
}

#[test]
fn what_is_not_followed_is_reported() {
    let open = |code: &str| {
        let (v, _) = steps(code, "retry");
        assert!(
            v["incomplete"] == true || v["unknown_count"].as_u64() > Some(0),
            "{v}"
        );
    };
    let classes: String = (0..7)
        .map(|i| format!("class C{i} {{ x = 1 }}\n"))
        .collect();
    let pick: String = (0..7)
        .map(|i| format!("n === {i} ? new C{i}() : "))
        .collect();
    open(&format!("{classes}class W {{ get x(){{ db.insert(1); return 1 }} }}\nexport function run(n){{ return ({pick} new W()).x }}"));
    let pick: String = (0..7)
        .map(|i| format!("n === {i} ? {{ x: {i} }} : "))
        .collect();
    open(&format!(
        "export function run(n){{ return ({pick} {{ get x(){{ db.insert(1); return 1 }} }}).x }}"
    ));
    let idle: String = (0..33)
        .map(|i| format!("class C{i} extends A {{}}\n"))
        .collect();
    open(&format!("class A {{ save(){{}} }}\n{idle}class Z extends A {{ save(){{ db.insert(1) }} }}\nexport function run(a: A){{ a.save() }}"));
}

#[test]
fn a_function_assigned_to_a_property_has_a_namesake() {
    let s = Sandbox::new();
    let own = "export const box: any = {}\nbox.go = function(){ db.insert(1) }\n";
    s.write("a.ts", own);
    let v = s.query_with(&s.root, "inspect", "go", &[]);
    assert_eq!(v["status"], "resolved", "{v}");
    let q = json!({"op":"inspect","name":"go","file":"a.ts","save_result":true});
    let id = super::edit::mcp(&s, q, false)["handle"].clone();
    s.write("a.ts", &format!("{own}export function go(){{}}\n"));
    let v = s.query_with(&s.root, "inspect", "go", &[]);
    assert_eq!(v["status"], "ambiguous", "{v}");
    let v = s.query_with(&s.root, "inspect", "go", &["--owner", "box"]);
    assert_eq!(v["location"]["line"], 2, "{v}");
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    assert_ne!(v["location"]["line"], 3, "{v}");
    // One function with two names is no conflict.
    s.write(
        "b.ts",
        "exports.stop = function stop(){}\nexports.end = stop\nfunction end(){}\n",
    );
    for name in ["stop", "end"] {
        let v = s.query_with(&s.root, "inspect", name, &[]);
        assert_eq!(v["status"], "resolved", "{v}");
    }
}

#[test]
fn comparison_includes_who_changes_an_input() {
    let s = Sandbox::new();
    let code = |name: &str, gap: &str| {
        format!("let rate = 1\n{gap}export function read(){{ return rate }}\nexport function {name}(){{ rate = 2 }}\n")
    };
    s.write("a.ts", &code("change", ""));
    let q = json!({"op":"inspect","name":"read","file":"a.ts","save_result":true});
    let id = super::edit::mcp(&s, q, false)["handle"].clone();
    s.write("a.ts", &code("change", "\n"));
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":&id}), false);
    assert_eq!(v["changed"]["inputs"], Value::Null, "{v}");
    s.write("a.ts", &code("update", ""));
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    assert!(v["changed"]["inputs"].to_string().contains("update"), "{v}");
}

#[test]
fn only_headers_of_the_platform_request_identify_it() {
    let identity = |code: &str| {
        let (v, _) = steps(code, "retry");
        v["protection"]["idempotency_keys"]
            .as_array()
            .map_or(0, Vec::len)
    };
    let send = "export function run(){ const send = fetch; return send('/pay', ";
    assert_eq!(
        identity(&format!(
            "{send}{{ method: 'POST', idempotencyKey: 'fixed' }}) }}"
        )),
        0
    );
    assert_eq!(
        identity(&format!(
            "{send}{{ headers: {{ 'idempotency-key': 'fixed' }} }}) }}"
        )),
        1
    );
    assert_eq!(
        identity(&format!(
            "{send}{{ headers: {{ meta: {{ 'idempotency-key': 'fixed' }} }} }}) }}"
        )),
        0
    );
}

#[test]
fn an_assigned_function_is_found_beside_a_declaration_at_its_place() {
    let s = Sandbox::new();
    s.write("a.ts", "function go(){}\n");
    s.write("b.ts", "const box: any = {}\n/*   */ go.x; box.go = () => db.insert(1)\nfunction run(){ box.go() }\n");
    s.write("c.ts", "box.     go = () => db.insert(1)\n");
    let v = s.query_with(&s.root, "inspect", "go", &[]);
    assert_eq!(v["candidates"]["observed"], 3, "{v}");
    for key in ["callers", "impact"] {
        let q = json!({"op":"inspect","name":"go","file":"b.ts","select":[key]});
        let v = super::edit::mcp(&s, q, false);
        assert_eq!(v["incomplete"], true, "{v}");
        assert!(v.get(key).is_none(), "{v}");
    }
}

#[test]
fn bound_functions_do_not_exhaust_memory() {
    let chain: String = (1..4000)
        .map(|i| format!("const f{i} = f{}.bind(null, {i})\n", i - 1))
        .collect();
    let (v, _) = steps(
        &format!("export function run(){{ const f0 = () => db.insert(1)\n{chain} f3999() }}"),
        "retry",
    );
    assert_eq!(v["incomplete"], true);
}

#[test]
fn assigned_functions_are_found_in_every_file() {
    let s = Sandbox::new();
    s.write("a.ts", "export function go(){}\n");
    s.write(
        "b.ts",
        "export const box: any = {}\nbox.go = () => helper()\nfunction helper(){ db.insert(1) }\n",
    );
    let v = s.query_with(&s.root, "inspect", "go", &[]);
    assert_eq!(v["status"], "ambiguous", "{v}");
    let q = json!({"op":"inspect","name":"go","file":"b.ts","select":["callees"]});
    let v = super::edit::mcp(&s, q, false);
    assert_eq!(v["incomplete"], true, "{v}");
    assert!(v.get("callees").is_none(), "{v}");
}

#[test]
fn comparison_sees_calls_that_begin_to_overlap() {
    let s = Sandbox::new();
    let code = |body: &str| {
        format!("async function a(){{ await db.insert(1) }}\nasync function b(){{ await db.insert(2) }}\nexport async function run(){{ {body} }}\n")
    };
    s.write("a.ts", &code("await a(); await b()"));
    let q = json!({"op":"inspect","name":"run","file":"a.ts","save_result":true});
    let id = super::edit::mcp(&s, q, false)["handle"].clone();
    s.write("a.ts", &code("await Promise.all([a(), b()])"));
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":id}), false);
    let changed = v["changed"]["after_failure"].to_string();
    assert!(changed.contains("same time"), "{v}");
}

#[test]
fn comparison_names_a_file_that_was_not_extracted_completely() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export function run(){ return 1 }\nfunction broken( {\n",
    );
    let q = json!({"op":"inspect","name":"run","file":"a.ts","save_result":true});
    let v = super::edit::mcp(&s, q, false);
    assert_eq!(v["partial_extraction"], true, "{v}");
    s.write("a.ts", "export function run(){ return 1 }\n");
    let v = super::edit::mcp(&s, json!({"op":"inspect","compare":v["handle"]}), false);
    assert!(v["gaps"].to_string().contains("extracted"), "{v}");
}

#[test]
fn a_choice_between_objects_reaches_their_properties() {
    let repeat = |value: &str, key: &str| {
        let code = format!("class A {{ k = 'a' }}\nclass B {{ k = 'b' }}\nexport function run(flag){{ const o: any = {value}; return fetch('/pay', {{ method: 'POST', headers: {{ 'Idempotency-Key': {key} }} }}) }}");
        network(&code)["identity"]["repeat"].to_string()
    };
    for value in [
        "Math.random() < .5 ? { k: 'a' } : { k: 'b' }",
        "Math.random() < .5 ? new A() : new B()",
        "Math.random() < .5 ? { k: 'a', t: Math.random() } : { k: 'b' }",
    ] {
        let said = repeat(value, "o.k");
        assert!(
            !said.starts_with("\"a repeated call sends"),
            "{value}: {said}"
        );
    }
    let items = repeat("Math.random() < .5 ? ['a'] : ['b']", "o[0]");
    assert!(!items.starts_with("\"a repeated call sends"), "{items}");
    let equal = repeat("Math.random() < .5 ? { k: 'a' } : { k: 'a' }", "o.k");
    assert!(equal.starts_with("\"a repeated call sends"), "{equal}");
    let given = repeat("flag ? { k: 'a' } : { k: 'b' }", "o.k");
    assert!(given.starts_with("\"a repeated call sends"), "{given}");
    let other = repeat("flag ? { k: 'a', t: Math.random() } : { k: 'b' }", "o.k");
    assert!(!other.contains("can send another key"), "{other}");
    let extra = "export function run(){ return fetch('/pay', { method: 'POST' }, { headers: { 'idempotency-key': 'fixed' } }) }";
    assert_eq!(network(extra)["identity"], Value::Null);
}

#[test]
fn a_method_of_a_literal_has_its_object() {
    for code in [
        "export const box = { run(){ this.save() }, save(){ db.insert(1) } }",
        "export const all = { box: { run(){ this.save() }, save(){ db.insert(1) } } }",
        "export default { run(){ this.save() }, save(){ db.insert(1) } }",
        "export function make(){ return { run(){ this.save() }, save(){ db.insert(1) } } }",
    ] {
        let (v, kinds) = steps(code, "retry");
        assert!(kinds.contains(&"db.write".to_owned()), "{code}: {v}");
    }
}

#[test]
fn an_accessor_may_be_overridden() {
    let base = "class Base { get value(){ return 1 } set value(v){} run(){ return this.value } put(){ this.value = 1 } }\nclass Sub extends Base { get value(){ return db.insert(1) } set value(v){ bus.emit(v) } }\n";
    let (v, kinds) = steps(base, "retry");
    assert!(kinds.contains(&"db.write".to_owned()), "{v}");
    let s = Sandbox::new();
    s.write("a.ts", base);
    let v = s.query_with(&s.root, "inspect", "put", &["--intent", "retry"]);
    assert!(v["effect_kinds"].to_string().contains("event"), "{v}");
}

#[test]
fn repeated_risks_do_not_add_up() {
    let mut code = String::from("function f0(){ JSON.parse('0') }\n");
    for i in 1..8 {
        let calls = format!("f{}(); ", i - 1).repeat(30);
        code.push_str(&format!("function f{i}(){{ {calls} }}\n"));
    }
    code.push_str("export function run(){ f7(); db.insert(1) }");
    let (_, kinds) = steps(&code, "retry");
    assert_eq!(kinds, ["db.write"]);
}

#[test]
fn a_derived_class_is_found_under_every_name_of_its_base() {
    let s = Sandbox::new();
    s.write(
        "base.ts",
        "export default class Base { run(){ this.save() } save(){} }\nexport { Base as Store }\n",
    );
    for (i, head) in [
        "import { Store as Parent } from './base'\nexport class A extends Parent",
        "import Parent from './base'\nexport class B extends Parent",
        "import * as base from './base'\nexport class C extends base.Store",
    ]
    .iter()
    .enumerate()
    {
        s.write(
            &format!("derived{i}.ts"),
            &format!("{head} {{ save = () => db.insert({i}) }}\n"),
        );
    }
    let v = inspect(&s, "Base.run", &[]);
    let row = kind(&v, "db.write");
    assert_eq!(row["sites"], 3, "{v}");
    assert_eq!((&row["at_least"], &row["at_most"]), (&json!(0), &json!(1)));
}

#[test]
fn an_interface_reaches_the_fields_of_its_classes() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "interface Box { value: number }\nclass C implements Box { value = 0; get(){ return this.value } }\nclass D { value = 0 }\nfunction set(b: Box){ b.value = 1 }\n",
    );
    let writers = |name: &str| inspect(&s, name, &["--select", "state"])["state"].to_string();
    assert!(writers("C.value").contains("\"owner\":\"set\""));
    assert!(!writers("D.value").contains("\"owner\":\"set\""));
}
