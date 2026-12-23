//! Objects that refuse changes, lists with holes, and values that the platform
//! passes through before it uses them.
use super::evidence::{inspect, kind};
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "one of both functions settles the promise",
        "db.write",
        ONE,
        "export async function run(flag){ await new Promise((ok, no) => (flag ? no : ok)(1)); db.insert(1) }",
    ),
    case(
        "a promise that has rejected wins the race",
        "db.write",
        None,
        "export async function run(){ await Promise.race([new Promise((_, no) => no(1)), 42]); db.insert(1) }",
    ),
    case(
        "one that rejects later does not",
        "db.write",
        ONE,
        "export async function run(){ await Promise.race([new Promise((_, no) => { setTimeout(() => no(1), 9) }), 42]); db.insert(1) }",
    ),
    case(
        "nor one that takes over another",
        "db.write",
        ONE,
        "export async function run(){ await Promise.race([new Promise(ok => ok(Promise.reject(1))), 42]); db.insert(1) }",
    ),
    case(
        "a request may be missing",
        "db.write",
        MAYBE,
        "export function run(flag){ const r = flag ? new Request('https://example.test') : null; if (!r) db.insert(1) }",
    ),
    case(
        "Reflect.set tells that an object is frozen",
        "db.write",
        ONE,
        "export function run(){ if (!Reflect.set(Object.freeze({ x: 1 }), 'x', 2)) db.insert(1) }",
    ),
    case(
        "and that another one is not",
        "db.write",
        None,
        "export function run(){ if (!Reflect.set({ x: 1 }, 'x', 2)) db.insert(1) }",
    ),
    case(
        "it runs a setter",
        "db.write",
        ONE,
        "export function run(){ Reflect.set({ set x(v){ db.insert(v) } }, 'x', 2) }",
    ),
    case(
        "and needs one next to a getter",
        "db.write",
        ONE,
        "export function run(){ if (!Reflect.set({ get x(){ return 1 } }, 'x', 2)) db.insert(1) }",
    ),
    case(
        "a sealed object keeps its properties",
        "db.write",
        ONE,
        "export function run(){ if (!Reflect.deleteProperty(Object.seal({ x: 1 }), 'x')) db.insert(1) }",
    ),
    case(
        "Reflect needs an object",
        "db.write",
        None,
        "export function run(){ Reflect.set(1 as any, 'x', 2); db.insert(1) }",
    ),
    case(
        "an object takes no new properties",
        "network",
        None,
        "export function run(){ const x: any = Object.preventExtensions({}); x.y = 1; fetch('/never') }",
    ),
    case(
        "but changes to old ones",
        "network",
        ONE,
        "export function run(){ const x: any = Object.preventExtensions({ y: 0 }); x.y = 1; delete x.y; fetch('/always') }",
    ),
    case(
        "a frozen instance does not change",
        "network",
        None,
        "class Box { x = 1 }\nexport function run(){ const box = Object.freeze(new Box()) as any; box.x = 2; fetch('/never') }",
    ),
    case(
        "a sealed one does",
        "network",
        ONE,
        "class Box { x = 1 }\nexport function run(){ const box = Object.seal(new Box()); box.x = 2; fetch('/always') }",
    ),
    case(
        "without new properties",
        "network",
        None,
        "class Box { x = 1 }\nexport function run(){ const box: any = Object.seal(new Box()); box.y = 2; fetch('/never') }",
    ),
    case(
        "and without a loss",
        "network",
        None,
        "class Box { x = 1 }\nexport function run(){ const box: any = Object.seal(new Box()); delete box.x; fetch('/never') }",
    ),
    case(
        "private fields are no properties",
        "network",
        ONE,
        "class Box { #x = 1; set(v){ this.#x = v } }\nexport function run(){ const box = Object.freeze(new Box()); box.set(2); fetch('/always') }",
    ),
    case(
        "a sealed list keeps its last item",
        "network",
        None,
        "export function run(){ Object.seal([1]).pop(); fetch('/never') }",
    ),
    case(
        "a frozen one keeps its values",
        "network",
        None,
        "export function run(){ Object.freeze([1]).fill(2); fetch('/never') }",
    ),
    case(
        "an empty one has nothing to fill",
        "network",
        ONE,
        "export function run(){ Object.freeze([]).fill(2); fetch('/always') }",
    ),
    case(
        "a sealed list can be filled",
        "network",
        ONE,
        "export function run(){ Object.seal([1]).fill(2); fetch('/always') }",
    ),
    case(
        "the items of a list are read between two results",
        "db.write",
        ANY,
        "export function run(){ Array.from({ length: 2, 0: 1, get 1(){ throw 1 } }, () => db.insert(1)) }",
    ),
    case(
        "a list of names decides about the order",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ get a(){ throw 1 }, get b(){ db.insert(1); return 1 } }, ['b', 'a']) }",
    ),
    case(
        "it reaches the getters of a class",
        "db.write",
        ONE,
        "class Row { get b(){ db.insert(1); return 1 } }\nexport function run(){ JSON.stringify(new Row(), ['b']) }",
    ),
    case(
        "a text contains what the replacer returns",
        "db.write",
        MAYBE,
        "export function run(){ JSON.stringify({}, (key, value) => key === '' ? { get x(){ db.insert(1); return 1 } } : value) }",
    ),
    case(
        "a later round replaces the accumulator",
        "db.write",
        ANY,
        "export function run(){ [1, 2, 3].reduce((fn: any, _, i) => { fn(); return i === 1 ? () => db.insert(1) : fn }, () => {}) }",
    ),
    case(
        "also in a long list",
        "db.write",
        ANY,
        "export function run(){ [1, 2, 3, 4, 5, 6, 7, 8].reduce((fn: any, _, i) => { fn(); return i === 6 ? () => db.insert(1) : fn }, () => {}) }",
    ),
    case(
        "a fold starts behind the holes",
        "db.write",
        ANY,
        "export function run(){ [, 1, 2].reduce((acc, x) => { if (acc === 1) db.insert(1); return acc }) }",
    ),
    case(
        "and leaves them out",
        "db.write",
        None,
        "export function run(){ [, 1].reduce(() => { db.insert(1); return 1 }) }",
    ),
    case(
        "an item can take the place of a hole",
        "db.write",
        ANY,
        "export function run(){ const all = [, 1]; all[0] = 2; all.forEach(() => db.insert(1)) }",
    ),
    case(
        "a joined list has the same holes",
        "db.write",
        ANY,
        "export function run(){ ([] as any[]).concat([,]).forEach(() => db.insert(1)) }",
    ),
    case(
        "the keys of a set are its values",
        "db.write",
        ANY,
        "export function run(){ for (const save of new Set([() => db.insert(1)]).keys()) save() }",
    ),
    case(
        "its entries have them twice",
        "db.write",
        ANY,
        "export function run(){ for (const [save] of new Set([() => db.insert(1)]).entries()) save() }",
    ),
    case(
        "a map has its own keys",
        "db.write",
        ANY,
        "export function run(){ for (const save of new Map([[() => db.insert(1), 1]]).keys()) save() }",
    ),
    case(
        "headers have no space around them",
        "db.write",
        ONE,
        "export function run(){ if (new Headers({ x: ' yes ' }).get('x') === 'yes') db.insert(1) }",
    ),
    case(
        "and are texts",
        "db.write",
        ONE,
        "export function run(){ const h = new Headers(); h.set('x', 1 as any); if (h.get('x') === '1') db.insert(1) }",
    ),
];

#[test]
fn refused_changes_and_missing_items_follow_the_language() {
    check(CASES);
}

#[test]
fn a_failed_copy_keeps_what_it_has_written() {
    let (v, _) = steps(
        "export function run(target: any){ Object.assign(target, { x: 1 }, { get y(){ throw 1 } }) }",
        "retry",
    );
    let write = kind(&v, "mutation.assign");
    assert_eq!(write["at_least"], 1, "{v}");
    let (v, _) = steps(
        "export function run(target: any){ Object.assign(target, { get y(){ throw 1 } }) }",
        "retry",
    );
    assert!(kind(&v, "mutation.assign").is_null(), "{v}");
}

#[test]
fn a_failed_method_changes_nothing() {
    let (v, _) = steps(
        "export function run(){ Object.freeze([1]).fill(2) }",
        "retry",
    );
    assert!(kind(&v, "mutation.array").is_null(), "{v}");
}

#[test]
fn views_share_their_memory() {
    let key = |code: &str| {
        let code = format!("export function run(){{ {code} }}");
        let (v, _) = steps(&code, "retry");
        let keys = &v["protection"]["idempotency_keys"];
        keys[0]["repeat"].as_str().unwrap_or_default().to_owned()
    };
    let pay = "fetch('/pay', { headers: { 'Idempotency-Key': bytes.join('-') } })";
    for fill in [
        "crypto.getRandomValues(bytes.subarray(0, 8))",
        "crypto.getRandomValues(new Uint8Array(bytes.buffer))",
        "const part = bytes.subarray(0, 8); part.set([Math.random() * 9])",
        "bytes[0] = Math.random() * 9",
        "new DataView(bytes.buffer).setInt8(0, Math.random() * 9)",
    ] {
        let found = key(&format!("const bytes = new Uint8Array(16); {fill}; {pay}"));
        assert!(found.contains("can send another key"), "{fill}: {found}");
    }
    let found = key(&format!("const bytes = new Uint8Array(16); {pay}"));
    assert!(found.contains("same key for equal arguments"), "{found}");
}

#[test]
fn an_object_that_leaves_is_not_stable() {
    let s = Sandbox::new();
    let stable = |code: &str| {
        s.write("a.ts", code);
        inspect(&s, "run", &["--from", "a.ts"])["inputs"]["items"][0]["stable"].clone()
    };
    let read = "export function run(){ return rates.eur }\n";
    let rest = "export function change(){ original.eur++ }\n";
    for alias in [
        "Object.seal(original)",
        "keep(original)",
        "flag ? original : { eur: 2 }",
    ] {
        let code = format!("const original = {{ eur: 1 }}\nconst rates = {alias}\n{read}{rest}");
        assert_eq!(stable(&code), "unknown", "{alias}");
    }
    for leak in [
        "register(rates)",
        "new Editor(rates)",
        "other = rates ?? null",
        "throw rates",
    ] {
        let code =
            format!("const rates = {{ eur: 1 }}\n{read}export function leak(){{ {leak} }}\n");
        assert_eq!(stable(&code), "unknown", "{leak}");
    }
    for write in [
        "Object.assign(rates, { eur: 2 })",
        "Reflect.set(rates, 'eur', 2)",
    ] {
        let code =
            format!("const rates = {{ eur: 1 }}\n{read}export function change(){{ {write} }}\n");
        assert_eq!(stable(&code), "no", "{write}");
    }
}

#[test]
fn numbers_in_memory_have_writers() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "import { randomFillSync as fill } from 'node:crypto'\nconst view = new Int32Array(4)\nexport function a(){ Atomics.store(view, 0, 1) }\nexport function b(){ fill(view) }\nexport function c(Atomics){ Atomics.store(view, 0, 1) }\n",
    );
    let v = inspect(&s, "view", &["--select", "uses"]);
    let uses = v["uses"]["items"].as_array().unwrap();
    let access: Vec<_> = uses.iter().map(|u| u["access"].as_str().unwrap()).collect();
    assert_eq!(access, ["mutate", "mutate", "argument"], "{v}");
}

#[test]
fn a_method_of_an_object_has_an_owner() {
    let s = Sandbox::new();
    s.write("a.ts", "export const cart = { save() { return 1 } }\n");
    let v = inspect(&s, "save", &["--from", "a.ts", "--line", "1"]);
    assert_eq!(v["owner"], "cart", "{v}");
}

/// A callback of a promise that the code waits for runs after the code has
/// given way. Another promise may have failed by then.
#[test]
fn awaited_callbacks_let_other_code_go_on() {
    let (v, _) = steps(
        "export async function run(){ const other = (async () => { await 0; db.insert(1) })(); await Promise.resolve().then(() => 0).then(() => bus.emit(1)); await other }",
        "retry",
    );
    let failures = v["after_failure"]["items"].as_array().unwrap();
    let failure = failures.iter().find(|f| f["kind"] == "db.write").unwrap();
    let event = &failure["after"][0];
    assert_eq!(event["kind"], "event", "{v}");
    assert_eq!(event["certain"], false, "{v}");
}
