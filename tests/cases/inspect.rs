use super::edit::mcp;
use super::*;

fn card(s: &Sandbox, name: &str, fields: &str) -> Value {
    s.query_with(&s.root, "inspect", name, &["--select", fields])
}

#[test]
fn selective_inspection_is_scoped_and_reusable() {
    let s = Sandbox::new();
    s.write(
        "a.ts",
        "export function save(x: number): number { db.insert(x); return x }",
    );
    s.write(
        "b.ts",
        "import {save as write} from './a'; function go(){write(1)}",
    );
    s.write("other.ts", "function save(){Math.random()}");
    let ambiguous = s.limited("inspect", "save", "1");
    assert_eq!(ambiguous["status"], "ambiguous");
    assert_eq!(ambiguous["output_limited"], true);
    let first = s.query_with(
        &s.root,
        "inspect",
        "save",
        &[
            "--from",
            "a.ts",
            "--save-result",
            "--select",
            "type,signature",
        ],
    );
    assert_eq!(first["type"], ": number");
    assert!(first["signature"].as_str().unwrap().contains("save("));
    for field in ["items", "effects", "properties", "callees", "unknown_count"] {
        assert!(first.get(field).is_none())
    }
    let id = first["handle"].as_str().unwrap();
    let next = mcp(
        &s,
        json!({"op":"inspect","handle":id,"select":["callers","effects"]}),
        false,
    );
    assert_eq!(next["callers"]["items"][0]["path"], "b.ts");
    assert_eq!(next["effects"]["items"][0]["kind"], "db.write");
    assert!(next.get("signature").is_none());
    s.write("a.ts", "export function save(){bus.emit(1)}");
    mcp(&s, json!({"op":"inspect","handle":id}), true);
}

#[test]
fn assertions_and_unknowns_survive_projection_and_limits() {
    let s = Sandbox::new();
    s.write(
        "app.ts",
        "function run(){bus.emit(1);bus.emit(2);plugin.invoke()}",
    );
    s.write(
        ".astlynx.json",
        r#"{"contracts":{"run":{"idempotence":true}}}"#,
    );
    let result = s.query_with(
        &s.root,
        "inspect",
        "run",
        &["--limit", "1", "--select", "effects,purity,determinism"],
    );
    assert_eq!(result["possible_conflicts"], json!(["idempotence"]));
    assert_eq!(result["unknown_count"], 1);
    assert_eq!(result["incomplete"], true);
    assert_eq!(result["effects"]["observed"], 3);
    assert_eq!(result["effects"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["output_limited"], true);
    // The summary covers all kinds, whatever the display limit is.
    let kinds = result["effect_kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), 2);
    assert!(kinds
        .iter()
        .any(|k| k["kind"] == "event" && k["at_least"] == 2 && k["at_most"] == 2));
    assert!(result["properties"].get("idempotence").is_none());
    for bad in [
        json!({"intent":"nope"}),
        json!({"select":[]}),
        json!({"select":["bogus"]}),
        json!({"select":["type","type"]}),
        json!({"select":["state"],"intent":"test"}),
        json!({"limit":0}),
        json!({"changed":true}),
    ] {
        let mut q = bad;
        q["op"] = json!("inspect");
        q["name"] = json!("run");
        mcp(&s, q, true);
    }
    let schema = mcp(&s, Value::Null, false);
    assert!(schema["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("inspect")));
    for intent in schema["intent"]["enum"].as_array().unwrap() {
        let text = mcp(
            &s,
            json!({"op":"inspect","intent":intent,"name":"run","format":"text"}),
            false,
        );
        assert!(text.as_str().unwrap().contains("app.ts"));
    }
}

#[test]
fn distinguish_parameter_callbacks_local_updates_and_deferred_writes() {
    let s = Sandbox::new();
    s.write(
        "logic.ts",
        r#"
    class Task { private value = 0; onTimeout(){this.value++; db.insert(1)} }
    function race(onTimeout?:()=>void){setTimeout(()=>onTimeout?.(),10)}
    function collect(a:number[]){ let j=0; for(let i=0;i<a.length;i++){a[j++]=a[i]} }
    function register(a:number[]){a.push(1);return ()=>a.splice(0,1)}
    function loop(){let i=0; i++}
    "#,
    );
    let race = s.get("explain", "race");
    assert!(!kinds(&race).contains(&"db.write"));
    assert_eq!(race["incomplete"], true);
    assert!(s.get("callers", "onTimeout")["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(s.get("callees", "race")["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["match"] == "callback" && r["name"] == "onTimeout"));
    let local = s.get("effects", "loop");
    assert_eq!(local["properties"]["purity"]["evidence"], "unknown");
    let collect = card(&s, "collect", "mutations,idempotence,purity");
    assert_eq!(collect["properties"]["idempotence"]["evidence"], "unknown");
    assert_eq!(collect["properties"]["purity"]["evidence"], "inferred");
    assert!(collect["mutations"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["scope"] == "argument"));
    let register = card(&s, "register", "effects");
    let writes = &register["effects"]["items"];
    assert_eq!(writes[0]["scope"], "argument");
    assert_eq!(writes[1]["timing"], "returned_callback");
    // The closure captures the array, which still belongs to the caller.
    assert_eq!(writes[1]["scope"], "argument");
    let field = card(&s, "value", "state");
    assert_eq!(field["state"]["items"][0]["access"], "read_write");
    assert_eq!(field["state"]["items"][0]["line"], 2);
    assert_eq!(
        card(&s, "onTimeout", "mutations")["mutations"]["items"][0]["scope"],
        "receiver"
    );
}

#[test]
fn conditional_effects_factory_uncertainty_and_reachable_sites() {
    let s = Sandbox::new();
    s.write("time.ts","export function expired(deadline:number, now=Date.now()){if(deadline<0) throw 'invalid';return deadline<now}");
    s.write(
        "app.ts",
        "import {expired as check} from './time'; function run(at:number){return check(at)} function fixed(){return check(10)}",
    );
    s.write("id.ts","const make=(()=>{return function gen(){return crypto.getRandomValues([])}})(); function consume(){return make()}");
    let run = card(&s, "run", "effects,throws,determinism");
    assert_eq!(run["throws"]["items"][0]["condition"], "deadline<0");
    let fixed = card(&s, "fixed", "effects,throws");
    assert_eq!(fixed["throws"]["observed"], 0);
    assert_eq!(fixed["ruled_out"][0]["condition"], "deadline<0");
    assert!(run["effects"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "time"
            && e["direct"] == false
            && e["certain"] == true
            && e["arguments"][0]
                .as_str()
                .unwrap()
                .contains("now=undefined")));
    assert_eq!(
        card(&s, "expired", "effects")["effects"]["items"][0]["condition"],
        "now === undefined"
    );
    let factory = s.get("explain", "consume");
    assert!(kinds(&factory).contains(&"random"));
    assert_eq!(factory["incomplete"], true);
    assert!(kinds(&factory).contains(&"factory"));
}

#[test]
fn incomplete_empty_lexical_probe_uses_existing_graph() {
    let s = Sandbox::new();
    s.write("too_big.ts", &" ".repeat((2 << 20) + 1));
    s.write("small.ts", "function foo(){}");
    s.get("index", "");
    let v = s.query_with(&s.root, "route", "missing", &["--task", "locate"]);
    assert_eq!(v["strategy"], "graph");
    assert_eq!(v["incomplete"], true);
}

#[test]
fn projected_reads_writes_and_distinct_dependencies() {
    let s = Sandbox::new();
    s.write(
        "store.ts",
        r#"class Store {
    private count = 0
    inc(){this.count++}
    reset(){this.count=0}
    peek(){return this.count}
}
function twice(){notify(); notify()}
function notify(){bus.emit(1)}
"#,
    );
    let state = card(&s, "count", "reads,writes");
    let lines = |k: &str| {
        state[k]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["line"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines("reads"), [3, 5]);
    assert_eq!(lines("writes"), [3, 4]);
    assert!(state.get("effects").is_none());
    assert_eq!(s.get("inspect", "count")["state"]["observed"], 3);
    let deps = card(&s, "twice", "dependencies,callees");
    assert_eq!(deps["dependencies"]["observed"], 1);
    assert_eq!(deps["callees"]["observed"], 2);
    assert!(deps.get("effects").is_none());
}

#[test]
fn inspect_watch_and_non_js_fallback() {
    let s = Sandbox::new();
    s.write("a.py", "def f():\n    return 3\n");
    let v = s.query_with(
        &s.root,
        "inspect",
        "f",
        &["--watch", "--select", "signature"],
    );
    assert!(v["generation"].is_string());
    assert!(v["signature"].as_str().unwrap().contains("def f"));
    let bad = s
        .cmd()
        .arg("inspect")
        .arg(&s.root)
        .args(["f", "--select", "unknown", "--intent", "cache"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

#[test]
fn conditional_local_alias_of_a_modeled_function() {
    let s = Sandbox::new();
    s.write("choice.ts",r#"
        function choose(seed?:number){let rand:()=>number; if(seed===undefined){rand=Math.random}else{rand=()=>seed} return rand()}
        function unused(){const read=Date.now;return read}
        function reassigned(){let rand=Math.random;rand=()=>0;return rand()}
    "#);
    let result = card(&s, "choose", "effects,determinism");
    assert!(result["effects"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "random" && e["condition"] == "rand is Math.random"));
    assert!(!kinds(&s.get("effects", "unused")).contains(&"time"));
    assert!(!kinds(&s.get("effects", "reassigned")).contains(&"random"));
}
