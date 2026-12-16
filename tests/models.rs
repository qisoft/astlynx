use astlynx::{
    languages::{manage, manage_model},
    Ledger,
};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};
use tempfile::tempdir;

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/prisma");
const MANIFEST: &str = include_str!("../examples/prisma/model.toml");

fn query(ledger: &Ledger, name: &str) -> Value {
    ledger
        .query(&json!({"root":ledger.home.join("project"),"op":"effects","name":name}))
        .unwrap()
}

fn kinds(result: &Value) -> Vec<&str> {
    result["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["model"]["id"] == "prisma")
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

#[test]
fn prisma_evidence_and_invalidation() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let root = home.join("project");
    fs::create_dir(&root).unwrap();
    let ledger = Ledger::new(home.into());
    let source = r#"import { PrismaClient as Client } from '@prisma/client';
const store = new Client();
export function load() { return store.user.findUnique({where:{id:1}}); }
function save() { store.user.create({}); store.user.deleteMany({}); }
function retry() { return store.$transaction([store.user.update({data:{visits:{increment:1}}})]); }
function indirect() { return retry(); }
function literal() {
    store.user.update({data:{note:"increment: 1"},where:{increment:1}});
    store.user.update({data:{visits:{increment:2}}, ...other});
    store.user.update({data:{visits:{increment:2}}, data:{}});
}
"#;
    fs::write(root.join("db.ts"), source).unwrap();
    assert!(kinds(&query(&ledger, "load")).is_empty());
    assert_eq!(query(&ledger, "load")["cached"], true);
    manage_model(home, "check", EXAMPLE).unwrap();
    assert_eq!(manage_model(home, "list", "").unwrap()["models"], json!([]));
    let installed = manage(home, "install", EXAMPLE).unwrap();
    let load = query(&ledger, "load");
    assert_eq!(kinds(&load), ["db.read"], "{load}");
    assert_eq!(load["cached"], false);
    let read = &load["effects"][0];
    assert_eq!(read["evidence"], "inferred");
    assert_eq!(read["model"]["digest"], installed["digest"]);
    assert_eq!(read["model"]["module"], "@prisma/client");
    assert_eq!(read["model"]["version"], "1.0.0");
    assert_eq!(
        kinds(&query(&ledger, "save")),
        ["db.write", "db.write", "db.delete"]
    );
    let indirect = query(&ledger, "indirect");
    assert_eq!(
        kinds(&indirect),
        ["transaction", "db.write", "mutation.increment"]
    );
    assert!(indirect["effects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["direct"] == false));
    for property in ["transactions", "idempotence"] {
        assert!(indirect["properties"][property]["risk"].is_string());
    }
    assert_eq!(kinds(&query(&ledger, "literal")), ["db.write"; 3]);
    fs::write(root.join("db.ts"), source.replace("increment:1", "set:1")).unwrap();
    assert_eq!(
        kinds(&query(&ledger, "indirect")),
        ["transaction", "db.write"]
    );
    fs::write(
        home.join("model.toml"),
        MANIFEST.replace("db.read", "custom.read"),
    )
    .unwrap();
    manage_model(home, "install", home.to_str().unwrap()).unwrap();
    assert_eq!(kinds(&query(&ledger, "load")), ["custom.read"]);
    fs::write(
        root.join(".astlynx.json"),
        r#"{"models":{"store.user.findUnique":["local"]}}"#,
    )
    .unwrap();
    let local = query(&ledger, "load");
    assert!(kinds(&local).is_empty());
    assert_eq!(local["effects"][0]["kind"], "local");
    fs::remove_file(root.join(".astlynx.json")).unwrap();
    assert_eq!(kinds(&query(&ledger, "load")), ["custom.read"]);
    manage_model(home, "remove", "prisma").unwrap();
    assert!(kinds(&query(&ledger, "load")).is_empty());
}

#[test]
fn requires_unambiguous_value_import_and_receiver() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let root = home.join("project");
    fs::create_dir(&root).unwrap();
    let ledger = Ledger::new(home.into());
    manage_model(home, "install", EXAMPLE).unwrap();
    let source = r#"import { PrismaClient } from '@prisma/client';
const p = new PrismaClient();
function ok(){ return p.user.findMany(); }
function shadow(p){ return p.user.findMany(); }
function local(PrismaClient){ const c = new PrismaClient(); return c.user.findMany(); }
function other(){ const p = fake(); return p.user.findMany(); }
function mutable(){ let c = new PrismaClient(); c = fake(); return c.user.findMany(); }
function computed(){ return p[table].findMany(); }
function unrelated(){ return user.findMany(); }
"#;
    fs::write(root.join("db.js"), source).unwrap();
    assert_eq!(kinds(&query(&ledger, "ok")), ["db.read"]);
    for name in [
        "shadow",
        "local",
        "other",
        "mutable",
        "computed",
        "unrelated",
    ] {
        assert!(kinds(&query(&ledger, name)).is_empty(), "{name}");
    }
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@prisma/client":["./stub"]}}}"#,
    )
    .unwrap();
    assert!(kinds(&query(&ledger, "ok")).is_empty());
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"baseUrl":"."}}"#,
    )
    .unwrap();
    assert_eq!(kinds(&query(&ledger, "ok")), ["db.read"]);
    fs::create_dir(root.join("@prisma")).unwrap();
    fs::write(
        root.join("@prisma/client.ts"),
        "export class PrismaClient {}",
    )
    .unwrap();
    assert!(kinds(&query(&ledger, "ok")).is_empty());
    fs::remove_file(root.join("@prisma/client.ts")).unwrap();
    assert_eq!(kinds(&query(&ledger, "ok")), ["db.read"]);
    fs::remove_file(root.join("tsconfig.json")).unwrap();
    fs::remove_file(root.join("db.js")).unwrap();
    for invalid in [
        source.replace("@prisma/client", "@other/client"),
        source.replace("import {", "import type {"),
        source.replace("{ PrismaClient }", "{ type PrismaClient }"),
        source.replace("{ PrismaClient }", "{ Mock as PrismaClient }"),
        source.replace(
            "const p =",
            "import { PrismaClient } from 'fake'; const p =",
        ),
        source.replace("function ok", "p = fake(); function ok"),
        source.replace("function ok", "p.user = fake(); function ok"),
        source.replace("function ok", "p.user.findMany = fake; function ok"),
    ] {
        fs::write(root.join("db.ts"), &invalid).unwrap();
        assert!(kinds(&query(&ledger, "ok")).is_empty(), "{invalid}");
    }
}

#[test]
fn validation_is_atomic_and_data_only() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let path = home.to_str().unwrap();
    manage(home, "install", EXAMPLE).unwrap();
    for data in [
        MANIFEST.replace("api = 1", "api = 2"),
        MANIFEST.replace("prisma", "../bad"),
        MANIFEST.replace("prisma\"", "other\""),
        MANIFEST.replace("findFirst\"", "findUnique\""),
        format!("command = 'tool'\n{MANIFEST}"),
        format!("{MANIFEST}{}", " ".repeat(65536)),
    ] {
        fs::write(home.join("model.toml"), data).unwrap();
        assert!(manage(home, "install", path).is_err());
    }
    fs::write(home.join("model.toml"), MANIFEST).unwrap();
    fs::write(home.join("analyzer.wasm"), "ignored").unwrap();
    assert!(manage(home, "install", path).is_err());
    assert!(manage_model(home, "install", "languages/python").is_err());
    let list = manage_model(home, "list", "").unwrap();
    assert_eq!(list["models"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["models"][0]["digest"],
        manage_model(home, "check", EXAMPLE).unwrap()["digest"]
    );
}

#[test]
fn archive_and_remote_transports_use_only_the_manifest() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let path = home.join("example.tgz");
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        fs::File::create(&path).unwrap(),
        flate2::Compression::fast(),
    ));
    for (name, data) in [
        ("package/model.toml", MANIFEST),
        ("package/build.rs", "panic!()"),
        (
            "package/package.json",
            r#"{"scripts":{"install":"exit 1"}}"#,
        ),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_cksum();
        tar.append_data(&mut h, name, data.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    let digest = manage(home, "install", path.to_str().unwrap()).unwrap()["digest"].clone();
    for (name, script, spec) in [
        (
            "npm",
            r#"[ "$*" = "pack --ignore-scripts --silent -- @example/prisma@1.2.3" ] && /bin/cp "$ARCHIVE" model.tgz"#,
            "npm:@example/prisma@1.2.3",
        ),
        (
            "curl",
            r#"while [ "$1" != "-o" ]; do shift; done
[ "$3" = "https://crates.io/api/v1/crates/example-model/1.2.3/download" ] && /bin/cp "$ARCHIVE" "$2""#,
            "crate:example-model@1.2.3",
        ),
    ] {
        let tool = home.join(name);
        fs::write(&tool, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_astlynx"))
            .env("ASTLYNX_HOME", home.join("state"))
            .env("PATH", home)
            .env("ARCHIVE", &path)
            .args(["install", spec])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["digest"],
            digest
        );
    }
}

#[test]
fn static_rules_follow_default_imports_in_tsx() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let root = home.join("project");
    fs::create_dir(&root).unwrap();
    let ledger = Ledger::new(home.into());
    fs::write(
        home.join("model.toml"),
        r#"api = 1
id = "storage"
version = "1"
module = "example-storage"
export = "default"
[[rules]]
receiver = "static"
methods = ["load"]
effects = ["fs.read"]
"#,
    )
    .unwrap();
    manage_model(home, "install", home.to_str().unwrap()).unwrap();
    fs::write(
        root.join("view.tsx"),
        r#"import storage from "example-storage";
function view() { return <div title="é">{storage.load().trim()}</div>; }
"#,
    )
    .unwrap();
    let result = query(&ledger, "view");
    let effects = result["effects"].as_array().unwrap();
    assert_eq!(
        effects
            .iter()
            .filter(|e| e["model"]["id"] == "storage" && e["kind"] == "fs.read")
            .count(),
        1,
        "{result}"
    );
    assert!(effects.iter().any(|e| e["kind"] == "dispatch"));
}
