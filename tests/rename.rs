use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::{fs, str};
use tempfile::TempDir;

const SOURCE: &str = "\"😀\"; const old = old; // old\r\nold('old');\r\n";
const SERVER: &str = r#"
import json, sys, pathlib
stream = sys.stdin.buffer
while True:
    for header in stream:
        if header.startswith(b'Content-Length:'):
            length = int(header.split(b':')[1])
        if not header.strip():
            break
    else:
        break
    msg = json.loads(stream.read(length))
    if 'id' not in msg:
        continue
    if msg['method'] == 'initialize':
        result = {'capabilities': {'renameProvider': {'prepareProvider': True}}}
    elif msg['method'] == 'textDocument/prepareRename':
        assert msg['params']['position'] == {'line':0, 'character':12}
        result = {'defaultBehavior': True}
    elif msg['method'] == 'textDocument/rename':
        def edit(col):
            return {'range': {'start': {'line': 0, 'character': col},
                              'end': {'line': 0, 'character': col + 3}},
                    'newText': msg['params']['newName']}
        result = {'documentChanges': [{'textDocument': msg['params']['textDocument'],
                                       'edits': [edit(18), edit(12)]}]}
        if msg['params']['newName'] == 'omitDefinition':
            result['documentChanges'][0]['edits'] = [edit(18)]
        extra = pathlib.Path('extra.ts')
        if extra.exists():
            result = {'changes': {msg['params']['textDocument']['uri']: [edit(18), edit(12)],
                                  extra.resolve().as_uri(): [edit(0)]}}
    else:
        result = None
    data = json.dumps({'jsonrpc':'2.0', 'id':msg['id'], 'result':result})
    print('Content-Length: %d\r\n\r\n%s' % (len(data), data), end='', flush=True)
"#;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("repo");
        let home = base.join("state");
        fs::create_dir(&root).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        fs::write(
            home.join("providers.json"),
            json!([{
                "language":"typescript", "command":"python3", "args":["-c", SERVER]
            }])
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("a.ts"), SOURCE).unwrap();
        Self {
            _dir: dir,
            root,
            home,
        }
    }
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_astlynx"));
        cmd.env("ASTLYNX_HOME", &self.home);
        cmd
    }
    fn rename(&self, args: &[&str]) -> Output {
        self.cmd()
            .arg("rename")
            .arg(&self.root)
            .args(args)
            .output()
            .unwrap()
    }
    fn mcp(&self, mut args: Value, error: bool) -> Value {
        args["root"] = json!(self.root);
        let mut child = self
            .cmd()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"astlynx","arguments":args
        }});
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let reply: Value =
            serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        assert_eq!(reply["result"]["isError"], error, "{reply}");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        if error || args["format"] == "text" {
            json!(text)
        } else {
            serde_json::from_str(text).unwrap()
        }
    }
    fn preview(&self) -> Value {
        let out = self
            .cmd()
            .arg("rename")
            .arg(&self.root)
            .args([
                "a.ts",
                "1",
                "13",
                "updated",
                "--provider",
                "python3",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            str::from_utf8(&out.stderr).unwrap()
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(v["token"].is_string(), "{v}");
        v
    }
    fn apply(&self, token: &str) -> Output {
        self.cmd()
            .arg("apply")
            .arg(&self.root)
            .arg(token)
            .output()
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.cmd().arg("stop").output();
    }
}

#[test]
fn cli_and_mcp_keep_lexical_hits_out_of_the_plan() {
    let f = Fixture::new();
    let dynamic = "obj['old']; old2; $old; _old; éold; // sensitive-content";
    fs::write(f.root.join("b.ts"), dynamic).unwrap();
    let preview = f.preview();
    let report = &preview["residuals"];
    assert_eq!(report["identifier"], "old");
    assert_eq!(report["truncated"], false);
    assert_eq!(
        report["hits"],
        json!([
            {"path":"a.ts","line":1,"column":27,"context":"comment"},
            {"path":"a.ts","line":2,"column":1,"context":"other"},
            {"path":"a.ts","line":2,"column":6,"context":"string"},
            {"path":"b.ts","line":1,"column":6,"context":"dynamic_access"}
        ])
    );
    assert!(!report.to_string().contains("sensitive-content"));
    let token = preview["token"].as_str().unwrap();
    let plan: Value = serde_json::from_slice(&fs::read(f.home.join(token)).unwrap()).unwrap();
    assert_eq!(plan["edit"], preview["result"]);
    assert!(plan.get("residuals").is_none());
    let mcp = f.mcp(json!({"op":"rename","file":"a.ts","line":1,"column":13,"new_name":"updated","provider":"python3"}), false);
    assert_eq!(mcp["residuals"], *report);
    assert_eq!(mcp["token"], token);
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    assert!(f.apply(token).status.success());
    assert_eq!(
        fs::read_to_string(f.root.join("a.ts")).unwrap(),
        SOURCE.replacen("old", "updated", 2)
    );
    assert_eq!(fs::read_to_string(f.root.join("b.ts")).unwrap(), dynamic);
    assert!(!f.apply(token).status.success());
}

#[test]
fn stale_preview_and_unsafe_or_incomplete_scans() {
    let f = Fixture::new();
    for path in ["ignored.ts", "credentials.ts", ".env.ts", "secrets.txt"] {
        fs::write(f.root.join(path), "// old").unwrap();
    }
    fs::write(f.root.join(".gitignore"), "ignored.ts\n").unwrap();
    let outside = f.home.join("outside.txt");
    fs::write(&outside, "old").unwrap();
    symlink(&outside, f.root.join("link.txt")).unwrap();
    fs::hard_link(&outside, f.root.join("hard.txt")).unwrap();
    fs::write(f.root.join("binary.txt"), b"old\0").unwrap();
    fs::write(f.root.join("bad.txt"), [0xff]).unwrap();
    fs::File::create(f.root.join("large.txt"))
        .unwrap()
        .set_len(2_097_153)
        .unwrap();
    fs::write(f.root.join("z.md"), "old ".repeat(97)).unwrap();
    let preview = f.preview();
    let report = &preview["residuals"];
    assert_eq!(report["hits"].as_array().unwrap().len(), 100);
    assert_eq!(report["hits"][3]["path"], "z.md");
    assert_eq!(report["truncated"], false);
    assert_eq!(report["skipped"], 5);
    fs::write(f.root.join("z.md"), "old ".repeat(98)).unwrap();
    let capped = f.preview();
    assert_eq!(capped["residuals"]["hits"], report["hits"]);
    assert_eq!(capped["residuals"]["truncated"], true);
    assert_eq!(capped["residuals"]["limit"], "hits");
    assert_eq!(capped["token"], preview["token"]);
    fs::write(f.root.join("other.ts"), "// old").unwrap();
    let out = f.apply(preview["token"].as_str().unwrap());
    assert!(!out.status.success());
    assert!(str::from_utf8(&out.stderr)
        .unwrap()
        .contains("stale preview"));
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
}

#[test]
fn edits_are_scoped_by_file_and_checked_again_before_writing() {
    let f = Fixture::new();
    let extra = f.root.join("extra.ts");
    fs::write(&extra, "old();   // old").unwrap();
    let preview = f.preview();
    let hits = preview["residuals"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 4);
    // This comment starts at exactly the same offset as an approved edit in a.ts.
    assert_eq!(
        hits[3],
        json!({"path":"extra.ts","line":1,"column":13,"context":"comment"})
    );
    fs::write(&extra, "old();   // changed").unwrap();
    assert!(!f.apply(preview["token"].as_str().unwrap()).status.success());
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    assert_eq!(fs::read_to_string(&extra).unwrap(), "old();   // changed");
    let fresh = f.preview();
    assert!(f.apply(fresh["token"].as_str().unwrap()).status.success());
    assert_eq!(
        fs::read_to_string(extra).unwrap(),
        "updated();   // changed"
    );
}

#[test]
fn tracked_edit_document_is_scanned_even_if_ignored() {
    let f = Fixture::new();
    fs::write(f.root.join("a.ts"), format!("{SOURCE}obj['old'];\n")).unwrap();
    for args in [["init", "-q"], ["add", "a.ts"]] {
        assert!(Command::new("git")
            .current_dir(&f.root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    fs::write(f.root.join(".gitignore"), "a.ts\n").unwrap();
    let preview = f.preview();
    let residuals = &preview["residuals"];
    assert_eq!(residuals["scanned"], 1);
    assert_eq!(residuals["hits"][3]["context"], "dynamic_access");
    assert_eq!(residuals["hits"][3]["path"], "a.ts");
}

fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn scoped_symbol_preview_and_cli_apply_verify_live_contents() {
    let f = Fixture::new();
    fs::write(f.root.join("extra.ts"), "old();").unwrap();
    fs::write(f.root.join("other.ts"), "const old = 1;").unwrap();
    let args = [
        "old",
        "updated",
        "--preview",
        "--from",
        "a.ts",
        "--provider",
        "python3",
        "--json",
    ];
    let v = success(f.rename(&args));
    assert_eq!(v["definition"], json!({"path":"a.ts","line":1,"column":13}));
    assert_eq!(
        v["summary"],
        json!({"old_name":"old","new_name":"updated","edits":3,
        "files":[{"path":"a.ts","edits":2},{"path":"extra.ts","edits":1}]})
    );
    assert_eq!(
        v["review"]["categories"],
        json!({"declarations":1,"imports":0,"calls":1,"other":1})
    );
    assert_eq!(v["review"]["locations"]["a.ts"], json!(["1:13", "1:19"]));
    assert_eq!(v["review"]["residual_counts"]["comment"], 1);
    assert_eq!(v["token"], f.preview()["token"]);
    let token = v["token"].as_str().unwrap();
    let text = String::from_utf8(f.rename(&args[..args.len() - 1]).stdout).unwrap();
    for piece in [
        "old → updated",
        "extra.ts",
        "1:13 1:19",
        "unresolved references unknown",
        "Warning",
        "comment",
        token,
    ] {
        assert!(text.contains(piece), "{text}");
    }
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    fs::write(f.root.join("notes.md"), "old").unwrap();
    let applied = success(f.rename(&["--apply", token, "--json"]));
    assert_eq!(applied["verification"]["matches_plan"], true);
    assert_eq!(applied["summary"], v["summary"]);
    assert_eq!(applied["residuals"]["hits"][0]["column"], 35);
    assert_eq!(applied["residuals"]["hits"][3]["path"], "notes.md");
    assert_eq!(applied["residuals"]["hits"][4]["path"], "other.ts");
    assert_eq!(applied["residuals"]["applied"], false);
    assert_eq!(
        fs::read_to_string(f.root.join("extra.ts")).unwrap(),
        "updated();"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("other.ts")).unwrap(),
        "const old = 1;"
    );
    assert_eq!(fs::read_to_string(f.root.join("notes.md")).unwrap(), "old");
    assert!(!f.rename(&["--apply", token]).status.success());
}

#[test]
fn mcp_symbol_preview_and_apply_require_separate_approval() {
    let f = Fixture::new();
    let mut request = json!({"op":"rename","name":"old","new_name":"updated","preview":true,"provider":"python3"});
    let preview = f.mcp(request.clone(), false);
    let token = &preview["token"];
    assert_eq!(preview["definition"]["column"], 13);
    request["format"] = json!("text");
    assert!(f
        .mcp(request.clone(), false)
        .as_str()
        .unwrap()
        .contains(token.as_str().unwrap()));
    request["line"] = json!(1);
    f.mcp(request, true);
    f.mcp(json!({"op":"rename","token":token}), true);
    f.mcp(json!({"op":"apply","token":token,"new_name":"other"}), true);
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    let applied = f.mcp(json!({"op":"apply","token":token}), false);
    assert_eq!(applied["verification"]["matches_plan"], true);
    assert_eq!(applied["residuals"]["hits"].as_array().unwrap().len(), 3);
    assert_eq!(
        fs::read_to_string(f.root.join("a.ts")).unwrap(),
        SOURCE.replacen("old", "updated", 2)
    );
}

#[test]
fn rejects_missing_ambiguous_misdirected_and_stale_renames() {
    let f = Fixture::new();
    let fail = |args: &[&str], message: &str| {
        let out = f.rename(args);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(message), "{err}");
    };
    fail(&["missing", "new", "--preview"], "no indexed definition");
    fail(
        &[
            "old",
            "omitDefinition",
            "--preview",
            "--provider",
            "python3",
        ],
        "selected definition",
    );
    let unavailable =
        success(f.rename(&["old", "new", "--preview", "--provider", "missing", "--json"]));
    assert!(unavailable.get("token").is_none() && unavailable["unavailable"].is_array());
    let preview = success(f.rename(&["old", "updated", "--preview", "--json"]));
    let token = preview["token"].as_str().unwrap();
    fail(&["--apply", token, "--preview"], "expected rename");
    fail(&["old", "other", "--apply", token], "expected rename");
    fail(&["--apply", "../other"], "invalid token");
    let wrong = f.home.join("another-root");
    fs::create_dir(&wrong).unwrap();
    let out = f
        .cmd()
        .arg("rename")
        .arg(wrong)
        .args(["--apply", token])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("wrong root"));
    let plan = f.home.join(token);
    let bytes = fs::read(&plan).unwrap();
    fs::write(&plan, b"{}").unwrap();
    fail(&["--apply", token], "invalid plan");
    fs::write(&plan, bytes).unwrap();
    fs::write(
        f.root.join("b.ts"),
        "const old = 1; function nested(){const old = 2;}",
    )
    .unwrap();
    fail(
        &["old", "updated", "--preview", "--limit", "1"],
        "ambiguous definition",
    );
    fail(
        &["old", "updated", "--preview", "--from", "b.ts"],
        "ambiguous definition",
    );
    fail(&["--apply", token], "stale preview");
    fs::write(f.root.join("extra.ts"), "older();").unwrap();
    fail(
        &[
            "old",
            "updated",
            "--preview",
            "--from",
            "a.ts",
            "--provider",
            "python3",
        ],
        "partial identifier",
    );
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
}

#[test]
fn post_write_mismatch_fails_cli_and_mcp() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    let f = Fixture::new();
    let socket = UnixListener::bind(f.home.join("sock")).unwrap();
    let responder = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = socket.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["op"], "apply");
            writeln!(
                stream,
                "{}",
                json!({"ok":{"verification":{"matches_plan":false,"failed":[{"path":"bad.ts"}]}}})
            )
            .unwrap();
        }
    });
    let token = "a".repeat(64);
    let response = f.rename(&["--apply", &token, "--json"]);
    assert!(!response.status.success());
    assert!(String::from_utf8_lossy(&response.stderr).contains("bad.ts"));
    let err = f.mcp(json!({"op":"apply","token":token}), true);
    assert!(err.as_str().unwrap().contains("bad.ts"));
    responder.join().unwrap();
}

#[test]
fn saved_declaration_uses_utf16_and_still_requires_approved_apply() {
    let f = Fixture::new();
    let server = SERVER
        .replace(
            "def edit(col):",
            r#"assert msg['params']['position'] == {'line':0,'character':12}
        def edit(col):"#,
        )
        .replace(
            "[edit(18), edit(12)]",
            "[edit(18)] if msg['params']['newName']=='wrong' else [edit(18), edit(12)]",
        );
    fs::write(
        f.home.join("providers.json"),
        json!([{
            "language":"typescript","command":"python3","args":["-c",server]
        }])
        .to_string(),
    )
    .unwrap();
    let search = f
        .cmd()
        .arg("definitions")
        .arg(&f.root)
        .args(["old", "--save-result", "--json"])
        .output()
        .unwrap();
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let page: Value = serde_json::from_slice(&search.stdout).unwrap();
    let handle = page["handle"].as_str().unwrap_or_else(|| panic!("{page}"));
    let preview = |new: &str| {
        f.cmd()
            .arg("rename")
            .arg(&f.root)
            .args(["--handle", handle, new, "--provider", "python3", "--json"])
            .output()
            .unwrap()
    };
    let rejected = preview("wrong");
    assert!(
        !rejected.status.success()
            && String::from_utf8_lossy(&rejected.stderr).contains("saved declaration"),
        "{rejected:?}"
    );
    let out = preview("updated");
    assert!(out.status.success(), "{out:?}");
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["residuals"]["identifier"], "old", "{plan}");
    let token = plan["token"].as_str().unwrap();
    let mut child = f
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(),"{}",json!({"id":1,"method":"tools/call","params":{
        "name":"astlynx","arguments":{"op":"rename","root":f.root,"handle":handle,"new_name":"updated","provider":"python3"}
    }})).unwrap();
    let reply: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    let mcp: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(mcp["token"], token);
    assert!(!f.apply(handle).status.success());
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    assert!(f.apply(token).status.success());
    assert!(fs::read_to_string(f.root.join("a.ts"))
        .unwrap()
        .contains("const updated = updated"));
    assert!(!preview("other").status.success());
}

#[test]
fn tsserver_receives_explicit_heap_and_reports_tree_budget() {
    let f = Fixture::new();
    let server = SERVER.replace(
        "if msg['method'] == 'initialize':",
        r#"if msg['method'] == 'initialize':
        options = msg['params']['initializationOptions']
        assert options['maxTsServerMemory'] == 700
        assert options['tsserver']['useSyntaxServer'] == 'never'"#,
    );
    let providers = json!([{"command":"python3","args":["-c",server],
        "language":"typescript","tsserver":true,"options":{"maxTsServerMemory":700}}])
    .to_string();
    fs::write(f.home.join("providers.json"), &providers).unwrap();
    let status = success(
        f.cmd()
            .env("ASTLYNX_MIB", "3000")
            .env("SEMLEDGER_MIB", "800")
            .arg("status")
            .arg(&f.root)
            .arg("--json")
            .output()
            .unwrap(),
    );
    assert_eq!(status["memory"]["tree_mib"], 3000);
    let reply = f.preview();
    assert_eq!(
        reply["memory"],
        json!({"tree_mib":3000,"source":"environment","tsserver_mib":700})
    );
    assert_eq!(
        fs::read_to_string(f.home.join("providers.json")).unwrap(),
        providers
    );
}

#[test]
fn provider_oom_survives_exit_without_leaking_logs_or_creating_a_preview() {
    for (failure, expected) in [
        (
            r#"data = json.dumps({'jsonrpc':'2.0','method':'window/logMessage','params':{'type':1,'message':'private V8 FatalProcessOutOfMemory'}})
        print('Content-Length: %d\r\n\r\n%s' % (len(data), data), end='', flush=True)
        sys.exit()"#,
            "FatalProcessOutOfMemory",
        ),
        (
            r#"sys.stderr.write('private ' + 'x'*100000 + ' JavaScript heap out of memory')
        sys.exit()"#,
            "heap out of memory",
        ),
        (
            r#"sys.stderr.write('private unrelated error')
        sys.exit()"#,
            "server closed stdout",
        ),
    ] {
        let f = Fixture::new();
        let server = SERVER.replace(
            "def edit(col):",
            &format!("{failure}\n        def edit(col):"),
        );
        fs::write(
            f.home.join("providers.json"),
            json!([{"language":"typescript","command":"python3",
            "tsserver":true,"args":["-c",server],"options":{"maxTsServerMemory":768}}])
            .to_string(),
        )
        .unwrap();
        let reply = success(
            f.cmd()
                .env("ASTLYNX_MIB", "3072")
                .arg("rename")
                .arg(&f.root)
                .args([
                    "a.ts",
                    "1",
                    "13",
                    "updated",
                    "--provider",
                    "python3",
                    "--json",
                ])
                .output()
                .unwrap(),
        );
        assert!(reply.get("token").is_none());
        assert_eq!(reply["evidence"], "unknown");
        let reason = reply["unavailable"][0].as_str().unwrap();
        assert!(
            reason.contains(expected) && !reason.contains("private"),
            "{reason}"
        );
        if expected == "server closed stdout" {
            assert!(!reason.contains("out of memory"));
        } else {
            for part in [
                "out of memory",
                "3072 MiB",
                "768 MiB",
                "ASTLYNX_MIB",
                "maxTsServerMemory",
            ] {
                assert!(reason.contains(part), "{reason}");
            }
        }
    }
}
