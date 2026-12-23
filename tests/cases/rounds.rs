//! What a value holds after loops, buffers, headers and modules have changed it,
//! and which code of other files runs then.
use super::evidence::{inspect, kind};
use super::semantics::{case, check, steps, Case, ANY, MAYBE, ONE};
use super::*;

const CASES: &[Case] = &[
    case(
        "a round calls what the one before has assigned",
        "db.write",
        ANY,
        "export function run(){ let save = () => {}; for (const x of [1, 2]) { save(); save = () => db.insert(x) } }",
    ),
    case(
        "the same with an object",
        "db.write",
        ANY,
        "export function run(){ let o = { save(){} }; for (let i = 0; i < 2; i++) { o.save(); o = { save(){ db.insert(1) } } } }",
    ),
    case(
        "an object with a length is a list",
        "db.write",
        ANY,
        "export function run(){ Array.from({ length: 2 }, () => db.insert(1)) }",
    ),
    case(
        "without a length it is empty",
        "db.write",
        None,
        "export function run(){ Array.from({ 0: 1 } as any, () => db.insert(1)) }",
    ),
    case(
        "a mapper is no item",
        "db.write",
        None,
        "export function run(){ [].map(x => x).forEach(() => db.insert(1)) }",
    ),
    case(
        "a comparison gets two items",
        "db.write",
        ANY,
        "export function run(){ const f = () => db.insert(1); [f, f].sort((a, b) => { b(); return 0 }) }",
    ),
    case(
        "a set passes its value twice",
        "db.write",
        ANY,
        "export function run(){ new Set([() => db.insert(1)]).forEach((_, save) => save()) }",
    ),
    case(
        "the values of an object come from its getters",
        "db.write",
        ONE,
        "export function run(){ const [save] = Object.values({ get save(){ return () => db.insert(1) } }); save() }",
    ),
    case(
        "a getter has a name as well",
        "db.write",
        Some((1, None)),
        "export function run(){ for (const k of Object.keys({ get a(){ return 1 } })) db.insert(k) }",
    ),
    case(
        "a getter supplies toJSON",
        "db.write",
        ONE,
        "export function run(){ JSON.stringify({ get toJSON(){ return () => { db.insert(1); return 1 } } }) }",
    ),
    case(
        "a frozen object refuses a copy",
        "db.write",
        None,
        "export function run(){ Object.assign(Object.freeze({ x: 1 }), { x: 2 }); db.insert(1) }",
    ),
    case(
        "a sealed one takes its own properties",
        "db.write",
        ONE,
        "export function run(){ Object.assign(Object.seal({ x: 1 }), { x: 2 }); db.insert(1) }",
    ),
    case(
        "a case that does not match stays out",
        "db.write",
        None,
        "export function run(x){ switch (1) { case 2: db.insert(1); break; case x: break } }",
    ),
    case(
        "there is nothing to delete",
        "db.write",
        ONE,
        "export function run(){ const o = null; if (delete o?.x) db.insert(1) }",
    ),
    case(
        "nothing runs after the end of the process",
        "db.write",
        None,
        "export function run(){ process.exit(0); db.insert(1) }",
    ),
    case(
        "one way ends the process",
        "db.write",
        ONE,
        "export function run(x){ if (x) process.exit(1); db.insert(1) }",
    ),
    case(
        "the options of an import run",
        "db.write",
        ONE,
        "export function run(){ import('./data.json', { with: { type: (db.insert(1), 'json') } }) }",
    ),
    case(
        "a callback that Promise.try runs",
        "db.write",
        ONE,
        "export async function run(){ await Promise.try((x) => { if (x) db.insert(1) }, 1) }",
    ),
    case(
        "the result of a promise decides",
        "db.write",
        None,
        "export async function run(){ if (await new Promise(ok => ok(false))) db.insert(1) }",
    ),
    case(
        "a list of promises keeps its values",
        "db.write",
        ONE,
        "export async function run(){ const [save] = await Promise.all([Promise.resolve(() => db.insert(1))]); save() }",
    ),
    case(
        "one of two ways settles",
        "event",
        MAYBE,
        "export async function run(x){ await new Promise((ok, no) => { if (x) ok(1); no(2) }).catch(() => bus.emit(1)) }",
    ),
];

#[test]
fn later_values_reach_earlier_code() {
    check(CASES);
}

fn repeat(body: &str) -> String {
    let code = format!("export function run(){{ {body} }}");
    let (v, _) = steps(&code, "retry");
    let rows = v["sequence"]["items"].as_array().unwrap();
    let sent = rows.iter().find(|r| r["kind"] == "network").unwrap();
    sent["identity"]["repeat"].as_str().unwrap_or("").into()
}

#[test]
fn headers_of_a_request_can_change() {
    let request = |change: &str| {
        repeat(&format!("const r = new Request('/pay', {{ method: 'POST', headers: {{ 'Idempotency-Key': 'fixed' }} }}); {change}; return fetch(r)"))
    };
    let same = "a repeated call sends the same key for equal arguments";
    assert_eq!(request(""), same);
    assert_eq!(
        request("r.headers.set('x-trace', crypto.randomUUID())"),
        same
    );
    let other = request("r.headers.set('idempotency-key', crypto.randomUUID())");
    assert!(other.contains("can send another key"), "{other}");
    assert_eq!(request("r.headers.delete('IDEMPOTENCY-KEY')"), "");
    assert!(!request("sign(r)").contains("same key for"));
    let made = "const h = new Headers({ 'Idempotency-Key': 'a' }); h.append('idempotency-key', String(Math.random())); return fetch('/pay', { headers: h })";
    assert!(repeat(made).contains("can send another key"));
}

#[test]
fn random_bytes_stay_in_their_buffer() {
    let key = |fill: &str| {
        repeat(&format!("const bytes = new Uint8Array(16); const other = bytes; {fill}; return fetch('/pay', {{ headers: {{ 'Idempotency-Key': bytes.join('-') }} }})"))
    };
    assert!(key("crypto.getRandomValues(bytes)").contains("can send another key"));
    assert!(key("crypto.getRandomValues(other)").contains("can send another key"));
    assert!(!key("").contains("can send another key"));
    let (v, _) = steps(
        "export function run(bytes){ crypto.getRandomValues(bytes) }",
        "state",
    );
    assert!(!kind(&v, "mutation.array").is_null(), "{v}");
}

#[test]
fn modules_give_away_their_last_export() {
    let s = Sandbox::new();
    s.write(
        "a.js",
        "exports.save = () => {}\nexports.save = () => db.insert(1)\n",
    );
    s.write(
        "b.js",
        "exports.save = () => db.insert(1)\nmodule.exports = { save(){}, load: () => {} }\nexports.load = () => db.insert(1)\n",
    );
    s.write(
        "c.js",
        "exports.save = () => {}\nif (globalThis.x) exports.save = () => db.insert(1)\n",
    );
    s.write("d.ts", "export default function () { db.insert(1) }\n");
    s.write("e.ts", "export default class { save(){ db.insert(1) } }\n");
    s.write(
        "f.ts",
        "import d from './d'\nimport E from './e'\nexport function a(){ require('./a').save() }\nexport function b(){ const m = require('./b'); m.save(); m.load() }\nexport function c(){ require('./c').save() }\nexport function d1(){ d() }\nexport function e1(){ new E().save() }\n",
    );
    let writes = |name: &str| {
        let v = inspect(&s, name, &["--from", "f.ts", "--intent", "retry"]);
        let open = !kind(&v, "dispatch").is_null();
        (kind(&v, "db.write")["at_least"].as_u64(), open)
    };
    assert_eq!(writes("a"), (Some(1), false));
    assert_eq!(writes("b"), (None, false));
    assert_eq!(writes("c"), (None, true));
    assert_eq!(writes("d1"), (Some(1), false));
    assert_eq!(writes("e1"), (Some(1), false));
}

#[test]
fn an_implementation_can_be_inherited() {
    let v = steps(
        "interface Store { save(): void }\nclass Parent { save(){ db.insert(1) } }\nclass Child extends Parent implements Store {}\nclass Other extends Parent implements Store {}\nexport function run(s: Store){ s.save() }",
        "retry",
    );
    let rows = v.0["sequence"]["items"].as_array().unwrap();
    let writes = rows.iter().filter(|r| r["kind"] == "db.write");
    assert_eq!(writes.count(), 1, "{}", v.0);
}

#[test]
fn private_names_belong_to_the_nearest_class() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export class Box {\n  #value = 1\n  read(){ return this.#value }\n  make(){\n    return class { #value = 2; put(x: any){ this.#value = x } }\n  }\n}\n",
    );
    let v = inspect(&s, "read", &["--from", "a.ts", "--intent", "cache"]);
    let input = &v["inputs"]["items"][0];
    assert_eq!(input["name"], "this.#value", "{v}");
    assert!(!input["writers"].to_string().contains("\"line\""), "{v}");
}

#[test]
fn a_spread_can_hold_a_handler() {
    let s = Sandbox::new();
    s.write(
        "a.tsx",
        "export function run(){ return <button {...{ onClick: () => db.insert(1) }} /> }\n",
    );
    let v = inspect(&s, "run", &["--from", "a.tsx", "--intent", "retry"]);
    assert!(!kind(&v, "db.write").is_null(), "{v}");
}

#[test]
fn a_clipped_line_is_not_exact() {
    let s = Sandbox::new();
    let long = "x".repeat(500);
    s.write(
        "a.ts",
        &format!("export function run(){{\n  return '{long}'\n}}\n"),
    );
    let out = s
        .cmd()
        .arg("inspect")
        .arg(&s.root)
        .arg("run")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("whole file"), "{text}");
    assert!(text.contains("except those that end in"), "{text}");
}
