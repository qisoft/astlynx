//! Objects that become texts or numbers, and values that arrive late.
use super::evidence::kind;
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a template asks an object for its text",
        "db.write",
        ONE,
        "export function run(){ const o = { toString(){ db.insert(1); return 'a' } }; return `${o}` }",
    ),
    case(
        "but not for its value",
        "db.write",
        None,
        "export function run(){ const o = { valueOf(){ db.insert(1); return 1 } }; return `${o}` }",
    ),
    case(
        "an operator does",
        "db.write",
        ONE,
        "class Price { valueOf(){ db.insert(1); return 1 } }\nexport function run(){ return new Price() as any * 2 }",
    ),
    case(
        "joining a list asks its items",
        "db.write",
        ONE,
        "export function run(){ const o = { toString(){ db.insert(1); return 'a' } }; return [o].join('-') }",
    ),
    case(
        "a strict comparison asks nobody",
        "db.write",
        None,
        "export function run(){ const o: any = { valueOf(){ db.insert(1); return 1 } }; return o === 1 }",
    ),
    case(
        "a name gets its first function in a loop",
        "db.write",
        ANY,
        "export function run(){ let save: any; for (const x of [1, 2]) { save?.(); save = () => db.insert(x) } }",
    ),
    case(
        "a promise hands on an object",
        "db.write",
        ONE,
        "export async function run(){ const store: any = await new Promise(ok => ok({ save(){ db.insert(1) } })); store.save() }",
    ),
    case(
        "also if it settles later",
        "db.write",
        MAYBE,
        "export async function run(){ const store: any = await new Promise(ok => setTimeout(() => ok({ save(){ db.insert(1) } }), 1)); store.save() }",
    ),
    case(
        "one of both values can be a promise",
        "db.write",
        MAYBE,
        "export async function run(flag){ const save = await (flag ? Promise.resolve(() => db.insert(1)) : () => {}); save() }",
    ),
    case(
        "a promise that never settles has no reason",
        "db.write",
        ONE,
        "export async function run(){ await Promise.all([Promise.race([]), Promise.reject(() => db.insert(1))]).catch((save: any) => save()) }",
    ),
    case(
        "headers return nothing from a write",
        "db.write",
        ONE,
        "export function run(){ const h = new Headers(); if (!h.set('x', '1')) db.insert(1) }",
    ),
    case(
        "a map returns itself",
        "db.write",
        None,
        "export function run(){ if (!new Map().set('x', '1')) db.insert(1) }",
    ),
    case(
        "a flat list has the inner items",
        "db.write",
        MAYBE,
        "export function run(){ const [save] = [[() => db.insert(1)]].flat(); save() }",
    ),
    case(
        "a method needs a function even without items",
        "db.write",
        None,
        "export function run(){ ([] as any).map(null); db.insert(1) }",
    ),
    case(
        "an instance lists its fields",
        "db.write",
        ONE,
        "class Tasks { save = () => db.insert(1) }\nexport function run(){ const [save] = Object.values(new Tasks()) as any; save() }",
    ),
    case(
        "a list of numbers reads its source",
        "db.write",
        ONE,
        "export function run(){ Uint8Array.from({ length: 1, get 0(){ db.insert(1); return 1 } }) }",
    ),
    case(
        "a getter of a class returns another object",
        "db.write",
        ONE,
        "class Row { get details(){ return { get token(){ db.insert(1); return 'x' } } } }\nexport function run(){ JSON.stringify(new Row(), ['details', 'token']) }",
    ),
    case(
        "a frozen list refuses a range",
        "db.write",
        None,
        "export function run(){ Object.freeze([1]).fill(2, 0); db.insert(1) }",
    ),
    case(
        "but not an empty one",
        "db.write",
        ONE,
        "export function run(){ Object.freeze([1]).fill(2, 1); db.insert(1) }",
    ),
];

#[test]
fn values_change_their_form_as_the_language_says() {
    check(CASES);
}

#[test]
fn a_key_made_of_an_object_or_shared_memory_is_not_stable() {
    let repeat = |code: &str| {
        let (v, _) = steps(code, "retry");
        let key = &v["protection"]["idempotency_keys"][0];
        key["repeat"].as_str().unwrap_or_default().to_owned()
    };
    let found = repeat("export function run(){ const token = { toString(){ return crypto.randomUUID() } }; fetch('/pay', { headers: { 'Idempotency-Key': `${token}` } }) }");
    assert!(found.contains("can send another key"), "{found}");
    let found = repeat("export function run(view){ fetch('/pay', { headers: { 'Idempotency-Key': Atomics.wait(view, 0, 0, 100) } }) }");
    assert!(found.contains("unknown"), "{found}");
}

#[test]
fn modules_that_hand_each_other_on_end() {
    let s = Sandbox::new();
    s.write(
        "a.js",
        "module.exports = require('./b'); module.exports.tag = 1\n",
    );
    s.write(
        "b.js",
        "module.exports = require('./a'); module.exports.tag = 1\n",
    );
    s.write(
        "c.js",
        "function run(){ require('./a')() }\nmodule.exports = { run }\n",
    );
    let v = super::evidence::inspect(&s, "run", &["--from", "c.js", "--intent", "retry"]);
    assert_eq!(kind(&v, "dispatch")["evidence"], "unknown", "{v}");
}
