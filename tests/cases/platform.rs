//! What the language and its built-ins do with functions and objects that they
//! are given.
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "an entry of a map passes its value first",
        "db.write",
        ANY,
        "export function run(){ new Map([['k', false]]).forEach((v) => { if (!v) db.insert(1) }) }",
    ),
    case(
        "and then its key",
        "db.write",
        None,
        "export function run(){ new Map([['', true]]).forEach((v, k) => { if (k) db.insert(1) }) }",
    ),
    case(
        "a loop over a map gets both",
        "db.write",
        ANY,
        "export function run(){ for (const [name, save] of new Map([['a', () => db.insert(1)]])) save() }",
    ),
    case(
        "the values of an object keep their names",
        "db.write",
        ANY,
        "export function run(){ for (const [, save] of Object.entries({ a: () => db.insert(1) })) save() }",
    ),
    case(
        "nothing is mapped without an item",
        "db.write",
        None,
        "export function run(){ Array.from([], () => db.insert(1)) }",
    ),
    case(
        "a mapped item takes the place of its source",
        "db.write",
        None,
        "export function run(){ const [a] = Array.from([1], () => false); if (a) db.insert(1) }",
    ),
    case(
        "a deleted property is not read",
        "db.write",
        None,
        "export function run(){ delete ({ get x(){ db.insert(1); return 1 } })?.x }",
    ),
    case(
        "an optional delete removes the property",
        "db.write",
        None,
        "export function run(){ const o: any = { x: 1 }; delete o?.x; if (o.x) db.insert(1) }",
    ),
    case(
        "the computed name of a method runs with the class",
        "db.write",
        ONE,
        "export function run(){ class C { [db.insert(1)]() {} } }",
    ),
    case(
        "one of two sources throws",
        "db.write",
        MAYBE,
        "export function run(flag){ Object.assign({}, flag ? { get a(){ throw 1 } } : { get a(){ return db.insert(1) } }) }",
    ),
    case(
        "a spread may replace an accessor",
        "db.write",
        MAYBE,
        "export function run(flag){ const o: any = { get save(){ return () => {} }, ...(flag ? { save: () => db.insert(1) } : {}) }; o.save() }",
    ),
    case(
        "a copied instance keeps its fields",
        "db.write",
        ONE,
        "class C { save = () => db.insert(1) }\nexport function run(){ const copy = { ...new C() }; copy.save() }",
    ),
    case(
        "and leaves its methods behind",
        "db.write",
        None,
        "class C { save(){ db.insert(1) } }\nexport function run(){ const copy: any = { ...new C() }; copy.save?.() }",
    ),
    case(
        "a field that was deleted replaces nothing",
        "db.write",
        MAYBE,
        "class C { save: any = () => 1 }\nexport function run(){ const c = new C(); delete c.save; const copy = { save(){ db.insert(1) }, ...c }; copy.save() }",
    ),
    case(
        "a text includes a property that looks private",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ get '#x'(){ db.insert(1); return 0 } }) }",
    ),
    case(
        "no test runs behind a certain match",
        "db.write",
        None,
        "export function run(x){ switch (1) { case x: break; case 1: break; case db.insert(1): break } }",
    ),
    case(
        "and the default is out of reach",
        "db.write",
        None,
        "export function run(x){ switch (1) { case x: break; default: db.insert(1); break; case 1: break } }",
    ),
    case(
        "Reflect calls what it is given",
        "db.write",
        ONE,
        "export function run(){ Reflect.apply(() => db.insert(1), null, []) }",
    ),
    case(
        "with the receiver and the arguments",
        "db.write",
        ONE,
        "export function run(){ Reflect.apply(function (this: any, a){ if (this.b && a) db.insert(1) }, { b: 1 }, [1]) }",
    ),
    case(
        "an arrow function is no constructor",
        "db.write",
        None,
        "export function run(){ new (() => db.insert(1) as any)() }",
    ),
    case(
        "toJSON gets the name of the value",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ a: { toJSON(key){ if (key === 'a') db.insert(1) } } }) }",
    ),
    case(
        "and an empty one at the top",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ toJSON(key){ if (key === '') db.insert(1) } }) }",
    ),
    case(
        "Object.assign without a target throws",
        "db.write",
        None,
        "export function run(){ (Object as any).assign(); db.insert(1) }",
    ),
    case(
        "an array without items has no keys",
        "db.write",
        MAYBE,
        "export function run(){ for (const k in [,]) { return } db.insert(1) }",
    ),
];

#[test]
fn built_ins_treat_values_as_the_language_does() {
    check(CASES);
}

/// All kinds of steps, with the calls to unknown code.
fn kinds(code: &str) -> Vec<String> {
    steps(code, "retry").1
}

#[test]
fn a_wrapped_object_stays_unknown() {
    for made in [
        "new Proxy(o, {})",
        "Object.create(o)",
        "Object.fromEntries([['save', o.save]])",
    ] {
        let code = format!("export function run(o){{ const p: any = {made}; p.save() }}");
        assert!(kinds(&code).contains(&"dispatch".into()), "{made}");
    }
}

#[test]
fn a_beacon_is_a_post_with_a_plain_result() {
    let (v, kinds) = steps(
        "export function run(){ if (navigator.sendBeacon('/e', '1')) db.insert(1) }",
        "retry",
    );
    assert_eq!(v["sequence"]["items"][0]["method"], "POST", "{v}");
    assert_eq!(kinds, ["network", "db.write"]);
}

#[test]
fn a_storage_call_can_fail() {
    let (v, _) = steps(
        "export function run(){ db.insert(1); localStorage.setItem('x', '1') }",
        "retry",
    );
    let failure = &v["after_failure"]["items"][0];
    assert_eq!(failure["kind"], "storage.write", "{v}");
    assert_eq!(failure["after"][0]["kind"], "db.write");
}

#[test]
fn the_process_is_an_input() {
    for (value, name) in [
        ("process.env[key]", "process.env[key]"),
        ("process.memoryUsage()", "process.memoryUsage()"),
        ("process.cwd()", "process.cwd()"),
    ] {
        let code = format!("export function run(key){{ return {value} }}");
        let (v, _) = steps(&code, "cache");
        let input = &v["inputs"]["items"][0];
        assert_eq!(
            (&input["name"], &input["stable"]),
            (&json!(name), &json!("no")),
            "{v}"
        );
        assert!(v["properties"]["determinism"]["basis"].is_null(), "{v}");
    }
}

#[test]
fn a_request_keeps_the_headers_it_was_made_with() {
    let (v, _) = steps(
        "export function run(){ const h: any = { 'Idempotency-Key': String(Math.random()) }; const r = new Request('https://a.example', { method: 'POST', headers: h, url: 'https://b.example' } as any); h['Idempotency-Key'] = 'x'; return fetch(r) }",
        "retry",
    );
    let rows = v["sequence"]["items"].as_array().unwrap();
    let sent = rows.iter().find(|r| r["kind"] == "network").unwrap();
    assert_eq!(
        sent["identity"]["repeat"], "a repeated call can send another key",
        "{v}"
    );
    assert_eq!(sent["url"], "https://a.example");
}
