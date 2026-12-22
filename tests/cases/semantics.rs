//! JavaScript semantics that decide whether a card is right. Each row gives
//! the fewest and most runs of one effect kind per normal return.
use super::*;

/// `None` as the upper bound means any number.
type Bounds = (u64, Option<u64>);

struct Case {
    name: &'static str,
    source: &'static str,
    kind: &'static str,
    bounds: Option<Bounds>,
}

const fn case(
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

const ONE: Option<Bounds> = Some((1, Some(1)));
const MAYBE: Option<Bounds> = Some((0, Some(1)));
const ANY: Option<Bounds> = Some((0, None));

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
];

#[test]
fn bounds_follow_the_language() {
    let s = Sandbox::new();
    for (i, c) in CASES.iter().enumerate() {
        s.write(&format!("c{i}.ts"), c.source);
    }
    for (i, c) in CASES.iter().enumerate() {
        let file = format!("c{i}.ts");
        let flags = ["--from", &file, "--intent", "retry"];
        let v = s.query_with(&s.root, "inspect", "run", &flags);
        let row = v["effect_kinds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["kind"] == c.kind);
        let found = row.map(|k| (k["at_least"].as_u64().unwrap(), k["at_most"].as_u64()));
        assert_eq!(found, c.bounds, "{}: {v}", c.name);
    }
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

fn steps(source: &str, intent: &str) -> (Value, Vec<String>) {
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
    for text in [
        "rows.get(name)?.push(row)",
        "rate = next",
        "step() { this.tidy() }",
    ] {
        assert!(shown.contains(text), "{text}: {v}");
    }
    // Long indirect bookkeeping is named instead.
    assert!(!shown.contains("this.a = 1"), "{v}");
    assert_eq!(v["source"]["omitted"], json!(["Box.tidy"]), "{v}");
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
