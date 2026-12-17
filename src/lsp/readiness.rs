//! Opt-in provider benchmark. The first marked site is the declaration.
//! Each other marker labels one use, independently of parser and LSP output.
use super::*;
use std::collections::BTreeSet;

type Site = (String, usize, usize);

fn fixture(ext: &str) -> Vec<(&'static str, &'static str)> {
    match ext {
        "ts" | "js" => {
            let names = if ext == "ts" {
                ["core.ts", "a.ts", "b.ts", "tsconfig.json"]
            } else {
                ["core.js", "a.js", "b.js", "jsconfig.json"]
            };
            vec![
                (names[0], "export function @leaf() { return 7 }"),
                (names[1], "import * as core from './core';\ncore.@leaf();"),
                (
                    names[2],
                    "import * as core from './core';\ncore.@leaf(); core.@leaf();",
                ),
                (
                    names[3],
                    r#"{"compilerOptions":{"moduleResolution":"node","allowJs":true}}"#,
                ),
            ]
        }
        "py" => vec![
            ("core.py", "def @leaf(): return 7"),
            ("a.py", "import core\ncore.@leaf()"),
            ("b.py", "import core\ncore.@leaf(); core.@leaf()"),
            ("pyrightconfig.json", r#"{"include":["."]}"#),
        ],
        "rs" => vec![
            ("src/lib.rs", "pub fn @leaf() -> i32 { 7 }\nmod a; mod b;"),
            ("src/a.rs", "pub fn a() { crate::@leaf(); }"),
            ("src/b.rs", "pub fn b() { crate::@leaf(); crate::@leaf(); }"),
            (
                "Cargo.toml",
                "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'",
            ),
        ],
        "cs" => vec![
            (
                "Core.cs",
                "public class Core { public static int @leaf() => 7; }",
            ),
            ("A.cs", "class A { int Run() => Core.@leaf(); }"),
            (
                "B.cs",
                "class B { int Run() => Core.@leaf() + Core.@leaf(); }",
            ),
            (
                "Sample.csproj",
                r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>"#,
            ),
        ],
        _ => unreachable!(),
    }
}

fn write_project(root: &Path, ext: &str) -> Result<Vec<Site>> {
    let mut labels = vec![];
    for (name, marked) in fixture(ext) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        for (line, text) in marked.lines().enumerate() {
            for (offset, _) in text.match_indices('@') {
                let col = text[..offset].replace('@', "").encode_utf16().count();
                labels.push((name.to_owned(), line, col));
            }
        }
        fs::write(path, marked.replace('@', ""))?;
    }
    Ok(labels)
}

fn score(root: &Path, labels: &[Site], result: &Value) -> Result<Value> {
    let mut seen = BTreeSet::new();
    if !result.is_null() {
        for loc in result.as_array().context("expected Locations")? {
            let path = Url::parse(strv(loc, "uri"))?
                .to_file_path()
                .map_err(|_| anyhow::anyhow!("invalid file URI"))?;
            let start = &loc["range"]["start"];
            seen.insert((
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                start["line"].as_u64().context("missing line")? as usize,
                start["character"].as_u64().context("missing column")? as usize,
            ));
        }
    }
    let expected: BTreeSet<_> = labels.iter().cloned().collect();
    Ok(json!({
        "declaration": seen.contains(&labels[0]),
        "uses_found": labels[1..].iter().filter(|s| seen.contains(*s)).count(),
        "uses_expected": labels.len() - 1,
        "missing": expected.difference(&seen).collect::<Vec<_>>(),
        "extra": seen.difference(&expected).collect::<Vec<_>>(),
    }))
}

#[test]
fn probe_must_add_distinct_locations_without_losing_the_first() {
    let a = json!({"uri":"file:///a.py","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}}});
    let mut b = a.clone();
    b["uri"] = json!("file:///b.py");
    let mut alternate = a.clone();
    alternate["uri"] = json!("file:/%61.py");
    alternate["metadata"] = json!(1);
    let first = json!([a, a]);
    assert_eq!(
        reference_scope(&json!([alternate]), "file:///a.py"),
        "document_only"
    );
    assert_eq!(
        reference_scope(&json!([{"uri":"file:///a.py"}]), "file:///a.py"),
        "unknown"
    );
    assert!(extends_references(&first, &json!([b, alternate])));
    assert!(!extends_references(&json!([a]), &json!([a, alternate])));
    assert!(!extends_references(&first, &json!([b, b])));
    assert!(!extends_references(&first, &Value::Null));
}

#[test]
fn labels_and_scoring_distinguish_partial_results() -> Result<()> {
    for ext in LANGUAGES {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let labels = write_project(root, ext)?;
        assert_eq!(labels.len(), 4);
        let mut rows = vec![];
        for (file, line, col) in &labels {
            let source = fs::read_to_string(root.join(file))?;
            assert!(source.lines().nth(*line).unwrap()[*col..].starts_with("leaf"));
            rows.push(
                json!({"uri":Url::from_file_path(root.join(file)).unwrap().as_str(),
                "range":{"start":{"line":line,"character":col}}}),
            );
        }
        assert_eq!(score(root, &labels, &json!(rows))?["uses_found"], 3);
        rows.truncate(1);
        assert_eq!(score(root, &labels, &json!(rows))?["uses_found"], 0);
        rows.push(rows[0].clone());
        rows[1]["range"]["start"]["character"] = json!(999);
        let partial = score(root, &labels, &json!(rows))?;
        assert_eq!(partial["missing"].as_array().unwrap().len(), 3);
        assert_eq!(partial["extra"].as_array().unwrap().len(), 1);
    }
    Ok(())
}

const LANGUAGES: [&str; 5] = ["ts", "js", "py", "rs", "cs"];

fn measure(ext: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("repo");
    let labels = write_project(&root, ext)?;
    let ledger = Ledger::new(dir.path().join("home"));
    let modules = ledger.languages.snapshot(&ledger.home, &[])?;
    let module = languages::find(&modules, ext).unwrap();
    let Some((provider, cmd)) = module
        .package
        .providers
        .iter()
        .find_map(|p| located(p).map(|cmd| (p, cmd)))
    else {
        println!("{}", json!({"ext":ext, "skip":"no provider on PATH"}));
        return Ok(());
    };
    let setup = match ext {
        "rs" => Some(("cargo", &["generate-lockfile", "--offline"][..])),
        "cs" => Some(("dotnet", &["restore", "-v:q", "-p:NuGetAudit=false"][..])),
        _ => None,
    };
    if let Some((command, args)) = setup {
        ensure!(
            Command::new(command)
                .args(args)
                .current_dir(&root)
                .status()?
                .success(),
            "{command} setup failed"
        );
    }
    let graph = ledger.query(&json!({"root":root,"op":"callers","name":"leaf"}))?;
    let (file, line, col) = &labels[0];
    let start = Instant::now();
    let mut memory = memory::Budget::estimate(&root, &modules);
    let options = options(&root, provider, &cmd, &mut memory)?;
    let Session {
        mut client,
        init,
        package_version: version,
    } = super::start(&root, provider, &cmd, options, memory)?;
    open_document(&mut client, &root.join(file), &module.id, false)?;
    let params = json!({"textDocument":{"uri":client.uri},"position":{"line":line,"character":col},"context":{"includeDeclaration":true}});
    let mut report = json!({"ext":ext,"provider":provider.command,
        "version":init["serverInfo"]["version"].as_str().or(version.as_deref()),
        "graph_callers":graph["items"].as_array().context("missing graph rows")?.len()});
    for (phase, wait) in [("cold", initial_wait(Some(module))), ("warm", 2400)] {
        client.pause(wait)?;
        let before = client.reference_requests;
        let sent = Instant::now();
        let result = client.request("textDocument/references", params.clone())?;
        let elapsed = sent.elapsed();
        let total = start.elapsed();
        report[phase] = score(&root, &labels, &result)?;
        report[phase]["wire_requests"] = json!(client.reference_requests - before);
        report[phase]["request_ms"] = json!(elapsed.as_millis());
        report[phase]["elapsed_ms"] = json!(total.as_millis());
    }
    println!("{report}");
    Ok(())
}

#[test]
#[ignore = "requires local language servers"]
fn live_references() {
    let mut failed = vec![];
    for ext in LANGUAGES {
        if let Err(e) = measure(ext) {
            eprintln!("{ext}: {e:#}");
            failed.push(ext);
        }
    }
    assert!(failed.is_empty(), "failed measurements: {failed:?}");
}
