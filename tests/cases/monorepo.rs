use super::*;

#[test]
fn named_barrels_bind_both_directions_and_refresh() {
    let s = Sandbox::new();
    s.write("storage.ts", "export function persist(){db.insert(1)}");
    s.write("index.ts", "export {persist} from './storage'");
    s.write("client.ts","import {persist} from './index'; export function handler(){persist()} function route(){handler()}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    assert_eq!(s.get("effects", "handler")["cached"], true);
    s.write(
        "bridge.ts",
        "import {persist as local} from './storage.js'; export {local as save}",
    );
    s.write("competitor.ts", "export function unrelated(){}");
    s.write(
        "public.ts",
        "export * from './bridge'; export * from './competitor'",
    );
    s.write("index.ts", "export {save as store} from './public'");
    s.write("client.ts","import {store as invoke} from './index'; export function handler(){invoke()} function route(){handler()}");
    s.write("unrelated.ts", "export function store(){Date.now()}");
    s.write(
        "other.ts",
        "import {store} from './unrelated'; function other(){store()}",
    );
    let effects = s.get("effects", "handler");
    assert_eq!(kinds(&effects), ["db.write"], "{effects}");
    assert_eq!(effects["effects"][0]["chain"][1]["path"], "storage.ts");
    let callers = s.get("callers", "persist");
    assert_eq!(callers["items"].as_array().unwrap().len(), 1, "{callers}");
    assert_eq!(callers["items"][0]["detail"], "invoke");
    assert_eq!(
        s.get("impact", "persist")["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(s.get("effects", "handler")["cached"], true);
    s.write("storage.ts", "export function persist(){db.read()}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.read"]);
    s.write("competitor.ts", "export function save(){fetch('/api')}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    s.write("index.ts", "export {store} from './unrelated'");
    assert_eq!(kinds(&s.get("effects", "handler")), ["time"]);
    assert_eq!(s.get("callers", "persist")["items"], json!([]));
}

#[test]
fn cycles_conflicts_and_type_only_exports() {
    let s = Sandbox::new();
    s.write(
        "client.ts",
        "import {save} from './a'; function handler(){save()}",
    );
    s.write("a.ts", "export {save} from './b'");
    s.write("b.ts", "export {save} from './a'");
    s.write("storage.ts", "export function save(){db.insert(1)}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    s.write("b.ts", "export * from './a'; export * from './storage'");
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    s.write("extra.ts", "export function save(){fetch('/api')}");
    s.write("b.ts", "export * from './extra'; export * from './storage'");
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    assert_eq!(s.get("callers", "save")["items"], json!([]));
    s.write(
        "b.ts",
        "export * from './extra'; export {save} from './storage'",
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    for source in [
        "export type {save} from './storage'",
        "export {type save} from './storage'",
        "function save(){db.insert(1)}",
    ] {
        s.write("b.ts", source);
        assert_eq!(
            kinds(&s.get("effects", "handler")),
            ["external"],
            "{source}"
        );
    }
}

#[test]
fn inherited_jsonc_is_relative_and_invalidates() {
    let s = Sandbox::new();
    for dir in ["config", "app/src", "lib"] {
        fs::create_dir_all(s.root.join(dir)).unwrap();
    }
    s.write(
        "tsconfig.json",
        r#"{"compilerOptions":{"paths":{"@api/*":["./lib/read"]}}}"#,
    );
    s.write(
        "app/tsconfig.json",
        r#"{/* local */ "extends":"../config/base",}"#,
    );
    s.write(
        "config/base.json",
        r#"{
        // Prefer a file that does not exist yet
        "compilerOptions":{"baseUrl":"../lib","paths":{"@api/*":["new","*",],},},
    }"#,
    );
    s.write(
        "app/src/client.ts",
        "import {save} from '@api/write'; function handler(){save()}",
    );
    s.write("lib/write.ts", "export function save(){db.insert(1)}");
    s.write("lib/read.ts", "export function save(){db.read()}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    assert_eq!(s.get("effects", "handler")["cached"], true);
    s.write("lib/new.ts", "export function save(){Date.now()}");
    assert_eq!(kinds(&s.get("effects", "handler")), ["time"]);
    fs::remove_file(s.root.join("lib/new.ts")).unwrap();
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    s.write(
        "config/base.json",
        r#"{"extends":"../app/tsconfig","compilerOptions":{"paths":{"@api/*":["../lib/read"]}}}"#,
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.read"]);
    s.write(
        "app/tsconfig.json",
        r#"{"extends":"../config/base","compilerOptions":{"paths":{"@api/*":["../lib/*"]}}}"#,
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
}

#[test]
fn workspace_declarations_and_package_exports() {
    let s = Sandbox::new();
    fs::create_dir_all(s.root.join("packages/db/src")).unwrap();
    s.write("packages/db/package.json",r#"{"name":"@app/db","exports":{".":{"import":"./src/index.js"},"./*":"./src/*.ts","./private":null}}"#);
    s.write(
        "packages/db/src/index.ts",
        "export {save} from '@app/db/write'",
    );
    s.write(
        "packages/db/src/write.ts",
        "export const save = () => db.write()",
    );
    s.write(
        "packages/db/src/private.ts",
        "export const save = () => db.read()",
    );
    s.write(
        "client.ts",
        "import {save} from '@app/db'; function handler(){save()}",
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    for workspaces in [json!(["packages/*"]), json!({"packages":["packages/*"]})] {
        s.write(
            "package.json",
            &json!({"workspaces":workspaces}).to_string(),
        );
        assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    }
    s.write("package.json", "{}");
    s.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    assert_eq!(s.get("effects", "handler")["cached"], true);
    assert_eq!(s.get("callers", "save")["items"][0]["path"], "client.ts");
    s.write(
        "pnpm-workspace.yaml",
        "packages: ['packages/*', '!packages/db']",
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    s.write("pnpm-workspace.yaml", "packages: [packages/*]");
    s.write(
        "packages/db/src/index.ts",
        "export {save} from '@app/db/private'",
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
    s.write(
        "packages/db/package.json",
        r#"{"name":"@app/db","main":"./src/private.js"}"#,
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.read"]);
}

#[test]
fn static_injections_callbacks_and_hooks() {
    let s = Sandbox::new();
    s.write("storage.ts", "export function persist(){db.insert(1)}");
    s.write(
        "client.tsx",
        r#"
        import {persist as save} from './storage';
        function batch(rows: string[]) { rows.forEach(save) }
        function Component() { React.useEffect(save, []); return <div/> }
        function run(write = save) { write() }
        function handler() { const deps = {write: save}; deps.write() }
        function unknown(deps: any) { deps.write() }
    "#,
    );
    for name in ["batch", "Component", "run", "handler"] {
        let v = s.get("effects", name);
        assert!(kinds(&v).contains(&"db.write"), "{name} {v}");
    }
    assert_eq!(kinds(&s.get("effects", "unknown")), ["dispatch"]);
    assert_eq!(
        s.get("callers", "persist")["items"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn javascript_entrypoint_and_duplicate_package_name() {
    let s = Sandbox::new();
    fs::create_dir_all(s.root.join("packages/one/src")).unwrap();
    s.write("package.json", r#"{"workspaces":["packages/*"]}"#);
    s.write("packages/one/package.json", r#"{"name":"storage"}"#);
    s.write(
        "packages/one/src/index.js",
        "export {insert as save} from './impl'",
    );
    s.write(
        "packages/one/src/impl.js",
        "export const insert = () => db.write()",
    );
    s.write(
        "client.js",
        "import {save} from 'storage'; function handler(write = save){write()}",
    );
    assert_eq!(kinds(&s.get("effects", "handler")), ["db.write"]);
    assert_eq!(s.get("callers", "insert")["items"][0]["path"], "client.js");
    fs::create_dir(s.root.join("packages/two")).unwrap();
    s.write("packages/two/package.json", r#"{"name":"storage"}"#);
    assert_eq!(kinds(&s.get("effects", "handler")), ["external"]);
}

#[test]
fn diff_reads_inherited_paths_from_each_revision() {
    let s = Sandbox::new();
    s.git(&["init", "-q"]);
    fs::create_dir(s.root.join("app")).unwrap();
    s.write("app/tsconfig.json", r#"{/* local */ "extends":"../base",}"#);
    s.write(
        "base.json",
        r#"{"compilerOptions":{"paths":{"@store":["./write"]}}}"#,
    );
    s.write(
        "app/client.ts",
        "import {save} from '@store'; function submit(){save()}",
    );
    s.write("write.ts", "export function save(){db.insert(1)}");
    s.write("read.ts", "export function save(){db.read()}");
    s.commit();
    s.write(
        "base.json",
        r#"{"compilerOptions":{"paths":{"@store":["./read"]}}}"#,
    );
    s.write(
        "app/client.ts",
        "import {save} from '@store'; function submit(){return save()}",
    );
    let v = s.changes("diff", &[]);
    let row = symbol(&v, "submit");
    assert_eq!(row["removed_effects"], json!(["db.write"]), "{v}");
    assert_eq!(row["added_effects"], json!(["db.read"]), "{v}");
    assert_eq!(row["incomplete_effects"], json!([]));
}
