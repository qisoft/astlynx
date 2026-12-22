//! Identity and contents of objects: receivers, instances, accessors, copies
//! and promises that settle elsewhere.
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
        MAYBE,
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
    assert!(repeat(both).contains("unknown"));
    let getter = "export function run(){ return fetch('/pay', { get method(){ return 'POST' } }) }";
    assert_eq!(network(getter)["method"], "POST");
}

#[test]
fn a_rejection_is_caught_where_it_is_awaited() {
    let caught = |code: &str| {
        let (v, _) = steps(code, "retry");
        let rows = v["sequence"]["items"].as_array().unwrap();
        let row = rows.iter().find(|r| r["kind"] == "error");
        row.unwrap_or_else(|| panic!("{v}"))["caught"] == true
    };
    let fail = "function fail(){ return Promise.reject(1) }\nasync function late(){ await 0; throw new Error() }\n";
    let run = |body: &str| caught(&format!("{fail}export async function run(){{ {body} }}"));
    assert!(!run("try { fail() } catch {}"));
    assert!(run("try { await fail() } catch {}"));
    assert!(run("const p = fail(); try { await p } catch {}"));
    assert!(run("const p = Promise.reject(1); try { await p } catch {}"));
    assert!(run("const p = late(); try { await p } catch {}"));
    assert!(!run("const p = late(); try { p } catch {}"));
    assert!(run("fail().catch(() => 1)"));
    assert!(!run("const p = fail(); await p"));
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
