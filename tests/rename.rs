use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::{fs, str};
use tempfile::TempDir;

const SOURCE: &str = "\"😀\"; const old = old; // old\r\nold('old');\r\n";
const SERVER: &str = r#"
import json, sys, pathlib, os
ids = set()
document = None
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
    if msg['method'] == 'textDocument/didOpen':
        assert document is None
        document = msg['params']['textDocument']
    if msg['method'] == 'textDocument/didClose':
        assert document['uri'] == msg['params']['textDocument']['uri']
        document = None
    if 'id' not in msg:
        continue
    assert msg['id'] not in ids
    ids.add(msg['id'])
    if msg['method'] == 'initialize':
        dep = pathlib.Path('node_modules/lib/index.ts')
        dependency = dep.read_text() if dep.exists() else ''
        result = {'capabilities': {'renameProvider': {'prepareProvider': True},
                  'referencesProvider': True, 'hoverProvider': True},
                  'serverInfo': {'version': str(os.getpid())}}
    elif msg['method'] == 'textDocument/references':
        assert document['uri'] == msg['params']['textDocument']['uri']
        start = {'line':0,'character':0}
        result = [{'uri': pathlib.Path('other.ts').resolve().as_uri(),
                   'range': {'start':start,'end':start},
                   'source':document['text'], 'dependency':dependency}]
    elif msg['method'] == 'textDocument/hover':
        sys.exit(1)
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
            for path in pathlib.Path('.').glob('caller*.ts'):
                result['changes'][path.resolve().as_uri()] = [edit(0)]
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
        if error || args["format"] == "text" || args["format"] == "agent" {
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
    assert_eq!(v["outcome"], "approval_required");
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
        "Unresolved references unknown",
        "Warning",
        "comment",
        "Only after approval",
        "astlynx apply ROOT TOKEN",
        token,
    ] {
        assert!(text.contains(piece), "{text}");
    }
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    fs::write(f.root.join("notes.md"), "old").unwrap();
    let applied = success(f.rename(&["--apply", token, "--json"]));
    assert_eq!(applied["outcome"], "verified");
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
    assert_eq!(preview["outcome"], "approval_required");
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
    assert_eq!(applied["outcome"], "verified");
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
    assert_eq!(unavailable["outcome"], "unavailable");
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
fn one_approval_verifies_every_file_even_beyond_the_default_query_limit() {
    let f = Fixture::new();
    fs::write(f.root.join("extra.ts"), "old();").unwrap();
    for i in 0..64 {
        fs::write(f.root.join(format!("caller{i}.ts")), "old();").unwrap();
    }
    let plan = success(f.rename(&["old", "updated", "--preview", "--json"]));
    assert_eq!(plan["summary"]["edits"], 67);
    assert_eq!(
        fs::read_to_string(f.root.join("caller63.ts")).unwrap(),
        "old();"
    );
    let report = success(f.apply(plan["token"].as_str().unwrap()));
    assert_eq!(report["outcome"], "verified");
    assert_eq!(report["changed"].as_array().unwrap().len(), 66);
    for i in 0..64 {
        assert_eq!(
            fs::read_to_string(f.root.join(format!("caller{i}.ts"))).unwrap(),
            "updated();"
        );
    }
}

fn stale_daemon(f: &Fixture, replies: Vec<Value>) -> std::thread::JoinHandle<()> {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    let socket = UnixListener::bind(f.home.join("sock")).unwrap();
    std::thread::spawn(move || {
        for reply in replies {
            for _ in 0..2 {
                let (mut stream, _) = socket.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                writeln!(stream, "{}", json!({"ok":reply})).unwrap();
            }
        }
    })
}

#[test]
fn incomplete_or_contradictory_verification_fails_cli_and_mcp() {
    let f = Fixture::new();
    let mut replies = vec![Value::Null, json!({"changed":["bad.ts"]})];
    for check in [
        json!({"matches_plan":false,"failed":[{"path":"bad.ts"}]}),
        json!({"matches_plan":"true","failed":[]}),
        json!({"matches_plan":true}),
        json!({"matches_plan":true,"failed":[{"path":"bad.ts"}]}),
    ] {
        replies.push(json!({"changed":[f.root.join("bad.ts")], "verification":check,
            "summary":{"old_name":"old","new_name":"updated","edits":1,"files":[{"path":"bad.ts","edits":1}]}}));
    }
    replies.push(json!({"outcome":"failed","changed":[f.root.join("bad.ts")],
        "verification":{"matches_plan":true,"failed":[]},
        "summary":{"old_name":"old","new_name":"updated","edits":1,"files":[{"path":"bad.ts","edits":1}]}}));
    replies.push(json!({"changed":[f.root.join("bad.ts")],
        "verification":{"matches_plan":true,"failed":[],"plan_id":blake3::hash("b".repeat(64).as_bytes()).to_hex().as_str()},
        "summary":{"old_name":"old","new_name":"updated","edits":1,"files":[{"path":"bad.ts","edits":1}]}}));
    replies.push(json!({"changed":[],"verification":{"matches_plan":true,"failed":[]}}));
    let count = replies.len();
    let responder = stale_daemon(&f, replies);
    let token = "a".repeat(64);
    for i in 0..count {
        let response = f.rename(&["--apply", &token, "--json"]);
        assert!(!response.status.success() && response.stdout.is_empty());
        let err = f.mcp(json!({"op":"apply","token":token}), true);
        let message = if i == 0 || i == count - 1 {
            "Post-write"
        } else {
            "bad.ts"
        };
        assert!(String::from_utf8_lossy(&response.stderr).contains(message));
        assert!(err.as_str().unwrap().contains(message));
    }
    responder.join().unwrap();
}

#[test]
fn agent_verification_failure_reaches_cli_and_mcp() {
    let f = Fixture::new();
    let failure = json!({"verification":{"matches_plan":false,"failed":[{"path":"bad.ts"}]}});
    let responder = stale_daemon(&f, vec![failure]);
    let token = "a".repeat(64);
    let response = f.rename(&["--apply", &token, "--format", "agent"]);
    assert!(!response.status.success());
    assert!(String::from_utf8_lossy(&response.stderr).contains("matches_plan=false"));
    let err = f.mcp(json!({"op":"apply","token":token,"format":"agent"}), true);
    assert!(err.as_str().unwrap().contains("bad.ts"));
    responder.join().unwrap();
}

#[test]
fn malformed_symbol_previews_never_expose_approval_tokens() {
    let f = Fixture::new();
    let plan = success(f.rename(&["old", "updated", "--preview", "--json"]));
    assert!(f.cmd().arg("stop").output().unwrap().status.success());
    let token = plan["token"].as_str().unwrap();
    let mut replies = vec![json!({}), json!({"token":token})];
    for flag in ["truncated", "incomplete"] {
        let mut bad = plan.clone();
        bad[flag] = json!(true);
        replies.push(bad);
    }
    for (field, invalid) in [
        ("/outcome", json!("verified")),
        ("/definition", json!({})),
        ("/definition/line", json!(0)),
        ("/definition/path", json!("other.ts")),
        ("/summary/new_name", json!("other")),
        ("/summary/old_name", json!("other")),
        ("/token", json!("bad")),
        ("/result", json!({})),
        ("/result", json!({"changes":{"a.ts":[]}})),
        ("/review/locations/a.ts/1", json!("bogus")),
        ("/review/locations/a.ts/1", json!("1:14")),
        ("/review/locations", Value::Null),
    ] {
        let mut bad = plan.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        replies.push(bad);
    }
    let count = replies.len();
    let responder = stale_daemon(&f, replies);
    for _ in 0..count {
        let response = f.rename(&["old", "updated", "--preview", "--from", "a.ts"]);
        assert!(!response.status.success() && response.stdout.is_empty());
        let err = f.mcp(
            json!({"op":"rename","name":"old","new_name":"updated","file":"a.ts"}),
            true,
        );
        assert!(!err.as_str().unwrap().contains(token));
    }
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
    let agent = f.mcp(
        json!({"op":"rename","handle":handle,"new_name":"updated","format":"agent"}),
        false,
    );
    assert!(agent.as_str().unwrap().contains(token));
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

fn agent_text(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn agent_preview_and_apply_keep_all_sites_and_verification() {
    let f = Fixture::new();
    fs::write(f.root.join("extra.ts"), "old();").unwrap();
    let preview = f.preview();
    let token = preview["token"].as_str().unwrap();
    let positional = agent_text(f.rename(&["a.ts", "1", "13", "updated", "--format", "agent"]));
    assert!(
        positional.contains("position \"a.ts\":1:13"),
        "{positional}"
    );
    assert!(positional.contains(token));
    assert!(positional.contains("definition unchecked"));
    assert!(!positional.contains("definition included"));
    assert_eq!(
        preview["review"]["checks"]["definition_in_edits"],
        Value::Null
    );
    let args = ["old", "updated", "--preview"];
    let text = agent_text(f.rename(&args));
    let json = agent_text(f.rename(&[&args[..], &["--json"]].concat()));
    let agent = agent_text(f.rename(&[&args[..], &["--format", "agent"]].concat()));
    eprintln!(
        "rename preview bytes: text={} json={} agent={}",
        text.len(),
        json.len(),
        agent.len()
    );
    assert!(
        agent.len() < text.len() && agent.len() < json.len(),
        "{agent}"
    );
    let mcp = f.mcp(
        json!({"op":"rename","name":"old","new_name":"updated","format":"agent"}),
        false,
    );
    assert_eq!(agent.trim_end(), mcp.as_str().unwrap());
    assert!(agent.contains("definition \"a.ts\":1:13"));
    for report in [&agent, &text] {
        assert!(
            report.contains(
                "Checked saved plan · file hashes=2 · edit positions=3 · definition included"
            ),
            "{report}"
        );
        assert!(
            report.contains("? edited \"a.ts\" 1:27 comment 2:1 other 2:6 string"),
            "{report}"
        );
        assert!(report.contains("approval"));
    }
    assert!(agent.trim_end().ends_with(token));
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    let applied = agent_text(f.rename(&["--apply", token, "--format", "agent"]));
    for report in [&agent, &applied] {
        for expected in [
            "old → updated",
            "edits=3 files=2",
            "UTF-16",
            "\"a.ts\" 1:13 1:19",
            "\"extra.ts\" 1:1",
            "Unresolved references unknown",
            "residuals=3 comment=1 other=1 string=1",
            "Semantic coverage is unknown",
        ] {
            assert!(report.contains(expected), "{expected} in {report}");
        }
        for raw in ["documentChanges", "newText", "file://", "range", "changes"] {
            assert!(!report.contains(raw), "{report}");
        }
    }
    assert!(applied.contains("matches_plan=true"));
    assert!(!applied.contains("Checked saved plan"));
    assert!(!applied.contains(token));
    assert_eq!(
        fs::read_to_string(f.root.join("extra.ts")).unwrap(),
        "updated();"
    );
    assert!(!f.apply(token).status.success());
}

#[test]
fn agent_keeps_scan_limits_separate_from_edits() {
    let f = Fixture::new();
    fs::write(f.root.join("long.md"), "old ".repeat(110)).unwrap();
    fs::write(f.root.join("bad.txt"), [0xff]).unwrap();
    let preview = f.preview();
    assert_eq!(preview["residuals"]["incomplete_edited_files"], json!([]));
    let token = preview["token"].as_str().unwrap();
    let request = json!({"op":"rename","file":"a.ts","line":1,"column":13,"new_name":"updated","format":"agent"});
    let agent = f.mcp(request, false);
    let agent = agent.as_str().unwrap();
    for piece in [
        "residuals=100",
        "truncated (\"hits\")",
        "skipped=1",
        "Residual scan truncated",
        "Edited files · residual scan complete",
        "3 in edited files · 97 elsewhere",
        "94 more elsewhere (see JSON)",
        "1:13 1:19",
        token,
    ] {
        assert!(agent.contains(piece), "{agent}");
    }
    let applied = f.mcp(json!({"op":"apply","format":"agent","token":token}), false);
    assert!(applied.as_str().unwrap().contains("matches_plan=true"));
    assert!(applied.as_str().unwrap().contains("1:13 1:19"));
    assert_eq!(
        fs::read_to_string(f.root.join("a.ts")).unwrap(),
        SOURCE.replacen("old", "updated", 2)
    );
}

#[test]
fn preview_distinguishes_local_parse_and_scan_gaps_from_repository_skips() {
    let f = Fixture::new();
    fs::write(f.root.join("extra.ts"), "old();\nconst = ;").unwrap();
    fs::write(f.root.join("caller.secret.ts"), "old(); // old").unwrap();
    fs::write(f.root.join("invalid.ts"), [0xff]).unwrap();
    fs::write(f.root.join("other.ts"), "obj['old']").unwrap();
    let mut request = json!({"op":"rename","name":"old","new_name":"updated"});
    let report = f.mcp(request.clone(), false);
    assert_eq!(
        report["review"]["checks"],
        json!({"saved_plan":true,"file_hashes":3,
        "edit_positions":4,"definition_in_edits":true})
    );
    assert_eq!(report["review"]["parser"]["items"][0]["path"], "extra.ts");
    assert_eq!(
        report["residuals"]["incomplete_edited_files"],
        json!(["caller.secret.ts"])
    );
    assert_eq!(report["skipped"], json!(["invalid.ts"]));
    for format in ["agent", "text"] {
        request["format"] = json!(format);
        let output = f.mcp(request.clone(), false);
        let output = output.as_str().unwrap();
        for expected in [
            "Repository parser diagnostics=1 · 1 in edited files",
            "! \"extra.ts\":2:",
            "(byte column) syntax error",
            "residual scan incomplete for [\"caller.secret.ts\"]",
            "Repository index skipped=1 · none in edited files",
            "? other \"other.ts\" 1:6 dynamic_access",
            "Semantic coverage is unknown",
        ] {
            assert!(output.contains(expected), "{output}");
        }
        assert!(output.ends_with(report["token"].as_str().unwrap()));
    }
}

#[test]
fn hit_limit_inside_an_edited_file_also_marks_unvisited_files() {
    let f = Fixture::new();
    fs::write(
        f.root.join("a.ts"),
        format!("{SOURCE}// {}", "old ".repeat(110)),
    )
    .unwrap();
    fs::write(f.root.join("extra.ts"), "old();").unwrap();
    let preview = f.preview();
    assert_eq!(preview["residuals"]["limit"], "hits");
    assert_eq!(
        preview["residuals"]["incomplete_edited_files"],
        json!(["a.ts", "extra.ts"])
    );
    let agent = agent_text(f.rename(&["old", "updated", "--preview", "--format", "agent"]));
    assert!(agent.contains("residual scan incomplete for [\"a.ts\",\"extra.ts\"]"));
    assert!(agent.contains("100 in edited files · 0 elsewhere"));
    assert!(agent.contains("\"extra.ts\" 1:1"));
    assert_eq!(agent.matches("? edited \"a.ts\"").count(), 1);
}

#[test]
fn truncated_parser_page_cannot_clear_edited_files_or_truncate_edits() {
    let f = Fixture::new();
    let nested = format!("{}target(){}", "(".repeat(260), ")".repeat(260));
    for n in 0..17 {
        fs::write(f.root.join(format!("0-{n}.ts")), &nested).unwrap();
    }
    fs::write(f.root.join("extra.ts"), format!("old(); {nested}")).unwrap();
    let report = f.preview();
    assert_eq!(report["review"]["parser"]["coverage_truncated"], true);
    assert_eq!(report["outcome"], "approval_required");
    let agent = agent_text(f.rename(&["old", "updated", "--preview", "--format", "agent"]));
    assert!(
        agent.contains("Repository parser extraction gaps=16 · 0 in edited files shown"),
        "{agent}"
    );
    assert!(agent.contains("further overlap unknown"));
    assert!(agent.contains("\"extra.ts\" 1:1"));
    assert!(agent
        .trim_end()
        .ends_with(report["token"].as_str().unwrap()));
}

#[test]
fn older_daemon_cannot_supply_checks_or_imply_local_coverage() {
    let f = Fixture::new();
    let mut plan = f.preview();
    assert!(f.cmd().arg("stop").output().unwrap().status.success());
    plan["review"].as_object_mut().unwrap().remove("parser");
    plan["residuals"]
        .as_object_mut()
        .unwrap()
        .remove("incomplete_edited_files");
    plan["review"]["checks"] =
        json!({"saved_plan":true,"file_hashes":999,"definition_in_edits":true});
    let responder = stale_daemon(&f, vec![plan]);
    let agent = agent_text(f.rename(&["a.ts", "1", "13", "updated", "--format", "agent"]));
    assert!(
        agent.contains("parser status unknown") && agent.contains("residual scan coverage unknown")
    );
    assert!(agent.contains("file hashes=1 · edit positions=2 · definition unchecked"));
    let report = f.mcp(
        json!({"op":"rename","file":"a.ts","line":1,"column":13,"new_name":"updated"}),
        false,
    );
    assert_eq!(
        report["review"]["checks"]["definition_in_edits"],
        Value::Null
    );
    responder.join().unwrap();
}

#[test]
fn agent_rejects_partial_views_before_writes() {
    let f = Fixture::new();
    let unavailable = agent_text(f.rename(&[
        "old",
        "updated",
        "--preview",
        "--format",
        "agent",
        "--provider",
        "missing",
    ]));
    assert!(unavailable.contains("unavailable") && !unavailable.contains("Token:"));
    let preview = f.preview();
    let token = preview["token"].as_str().unwrap();
    for (flag, field, value) in [
        ("--budget", "budget", 1024),
        ("--max-tokens", "max_tokens", 1024),
        ("--limit", "limit", 1),
        ("--expand", "expand", 1),
    ] {
        let out = f.rename(&[
            "old",
            "updated",
            "--preview",
            "--format",
            "agent",
            flag,
            &value.to_string(),
        ]);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains(token));
        let out = f
            .cmd()
            .arg("apply")
            .arg(&f.root)
            .args([token, "--format", "agent", flag, &value.to_string()])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let err = f.mcp(
            json!({"op":"rename","name":"old","new_name":"updated","format":"agent",field:value}),
            true,
        );
        assert!(!err.as_str().unwrap().contains(token));
        f.mcp(
            json!({"op":"apply","token":token,"format":"agent",field:value}),
            true,
        );
    }
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    let applied = agent_text(
        f.cmd()
            .arg("apply")
            .arg(&f.root)
            .args([token, "--format", "agent"])
            .output()
            .unwrap(),
    );
    assert!(applied.contains("matches_plan=true"));
}

fn refs(file: &str) -> Value {
    json!({"op":"lsp", "file":file, "method":"references", "line":1, "column":13,
        "reuse_lsp":true, "provider":"python3"})
}

#[test]
fn opt_in_shares_a_worker_across_cli_mcp_and_native_previews_until_apply() {
    let f = Fixture::new();
    let first = success(
        f.cmd()
            .arg("lsp")
            .arg(&f.root)
            .args([
                "a.ts",
                "1",
                "13",
                "references",
                "--reuse-lsp",
                "--provider",
                "python3",
                "--json",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(first["lsp_reused"], false, "{first}");
    let warm = f.mcp(refs("a.ts"), false);
    assert_eq!(warm["lsp_reused"], true, "{warm}");
    assert_eq!(warm["version"], first["version"]);
    assert_eq!(warm["reference_attempts"], 1);
    let preview = success(f.rename(&[
        "old",
        "updated",
        "--preview",
        "--reuse-lsp",
        "--provider",
        "python3",
        "--json",
    ]));
    assert_eq!(preview["outcome"], "approval_required");
    assert_eq!(preview["lsp_reused"], true, "{preview}");
    assert_eq!(preview["version"], first["version"]);
    let second = f.mcp(json!({"op":"rename","name":"old","new_name":"another","reuse_lsp":true,"provider":"python3"}), false);
    assert_eq!(second["version"], first["version"]);
    assert_ne!(second["token"], preview["token"]);
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    let applied = success(f.apply(preview["token"].as_str().unwrap()));
    assert_eq!(applied["outcome"], "verified");
    assert_eq!(applied["verification"]["matches_plan"], true);
    let after = f.mcp(refs("a.ts"), false);
    assert_eq!(after["lsp_reused"], false);
    assert_ne!(after["version"], first["version"]);
    assert!(after["result"][0]["source"]
        .as_str()
        .unwrap()
        .contains("updated"));
    let stale = f.apply(second["token"].as_str().unwrap());
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale preview"));
    assert!(f.cmd().arg("stop").output().unwrap().status.success());
    let pid = after["version"].as_str().unwrap().parse::<i32>().unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
}

#[test]
fn warm_worker_checks_documents_dependencies_configuration_and_root() {
    let f = Fixture::new();
    let dependency = f.root.join("node_modules/lib/index.ts");
    fs::create_dir_all(dependency.parent().unwrap()).unwrap();
    fs::write(&dependency, "one").unwrap();
    fs::write(f.root.join("other.ts"), "other").unwrap();
    let first = f.mcp(refs("a.ts"), false);
    let other = f.mcp(refs("other.ts"), false);
    assert_eq!(other["version"], first["version"]);
    assert_eq!(other["result"][0]["source"], "other");
    fs::write(f.root.join("other.ts"), "edits").unwrap();
    let changed = f.mcp(refs("other.ts"), false);
    assert_eq!(changed["lsp_reused"], false);
    assert_eq!(changed["result"][0]["source"], "edits");
    fs::write(&dependency, "two").unwrap();
    let changed = f.mcp(refs("other.ts"), false);
    assert_eq!(changed["lsp_reused"], false);
    assert_eq!(changed["result"][0]["dependency"], "two");
    fs::write(f.root.join("tsconfig.json"), "{}").unwrap();
    assert_eq!(f.mcp(refs("other.ts"), false)["lsp_reused"], false);
    let providers = json!([{
        "language":"typescript", "command":"python3", "args":["-c", SERVER], "options":{"strict":true}
    }]);
    fs::write(f.home.join("providers.json"), providers.to_string()).unwrap();
    assert_eq!(f.mcp(refs("other.ts"), false)["lsp_reused"], false);
    let mut second = Fixture::new();
    second.home = f.home.clone();
    assert_eq!(second.mcp(refs("a.ts"), false)["lsp_reused"], false);
    assert_eq!(second.mcp(refs("a.ts"), false)["lsp_reused"], true);
}

#[test]
fn external_dependency_links_disable_reuse() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    let dep = outside.path().join("index.ts");
    fs::write(&dep, "one").unwrap();
    fs::create_dir(f.root.join("node_modules")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.root.join("node_modules/lib")).unwrap();
    assert_eq!(f.mcp(refs("a.ts"), false)["lsp_reused"], false);
    fs::write(&dep, "two").unwrap();
    let changed = f.mcp(refs("a.ts"), false);
    assert_eq!(changed["lsp_reused"], false);
    assert_eq!(changed["result"][0]["dependency"], "two");
}

#[test]
fn default_is_cold_and_failed_servers_are_discarded() {
    let f = Fixture::new();
    let mut cold = refs("a.ts");
    cold.as_object_mut().unwrap().remove("reuse_lsp");
    let first = f.mcp(cold.clone(), false);
    assert!(first.get("lsp_reused").is_none());
    cold["reuse_lsp"] = json!(false);
    let second = f.mcp(cold.clone(), false);
    assert_ne!(first["version"], second["version"]);
    cold["reuse_lsp"] = json!("true");
    assert!(f.mcp(cold, true).as_str().unwrap().contains("boolean"));
    assert_eq!(f.mcp(refs("a.ts"), false)["lsp_reused"], false);
    let mut broken = refs("a.ts");
    broken["method"] = json!("hover");
    assert!(f.mcp(broken, false)["unavailable"].is_array());
    assert_eq!(f.mcp(refs("a.ts"), false)["lsp_reused"], false);
}

#[test]
fn warm_provider_oom_reports_limits_and_retires_the_worker() {
    let f = Fixture::new();
    let script = SERVER.replace(
        "sys.exit(1)",
        "sys.stderr.write('private JavaScript heap out of memory')\n        sys.exit(1)",
    );
    fs::write(
        f.home.join("providers.json"),
        json!([{
            "language":"typescript", "command":"python3", "args":["-c",script],
            "tsserver":true, "options":{"maxTsServerMemory":700}
        }])
        .to_string(),
    )
    .unwrap();
    let first = f.mcp(refs("a.ts"), false);
    let warm = f.mcp(refs("a.ts"), false);
    assert_eq!(warm["lsp_reused"], true, "{warm}");
    assert_eq!(warm["memory"], first["memory"]);
    assert_eq!(warm["memory"]["tsserver_mib"], 700);
    let mut request = refs("a.ts");
    request["method"] = json!("hover");
    let failed = f.mcp(request, false);
    let reason = failed["unavailable"][0].as_str().unwrap();
    assert!(
        reason.contains("out of memory") && reason.contains("700 MiB"),
        "{reason}"
    );
    assert!(!reason.contains("private"));
    assert_eq!(f.mcp(refs("a.ts"), false)["lsp_reused"], false);
}

fn reexport_fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(f.root.join("a.ts"), "export const old = 1;").unwrap();
    fs::write(f.root.join("b.ts"), "export {old} from './a';").unwrap();
    fs::write(f.root.join("c.ts"), "import {old} from './b'; old();").unwrap();
    let server = SERVER
        .replace(
            "dep = pathlib.Path",
            r#"prefs = msg['params']['initializationOptions']['preferences']
        assert prefs['quotePreference'] == 'single'
        follow = prefs.get('providePrefixAndSuffixTextForRename') is False
        dep = pathlib.Path"#,
        )
        .replace(
            "== {'line':0, 'character':12}",
            "== {'line':0, 'character':13}",
        )
        .replace(
            "    else:\n        result = None",
            r#"        def uri(name): return pathlib.Path(name).resolve().as_uri()
        new = msg['params']['newName']
        changes = {uri('a.ts'):[edit(13)], uri('b.ts'):[edit(8)]}
        if follow:
            if new == 'exhausted':
                sys.stderr.write('JavaScript heap out of memory')
                sys.exit(1)
            consumer = pathlib.Path('c.ts').read_text()
            changes[uri('c.ts')] = [edit(consumer.index('old')), edit(consumer.rindex('old'))]
            if new == 'incomplete': changes[uri('c.ts')].pop()
            if new == 'missing': del changes[uri('b.ts')]
            if new == 'complex': changes[uri('b.ts')][0]['newText'] += ' as old'
            if new == 'outside': changes[uri('../other.ts')] = [edit(0)]
        else:
            changes[uri('b.ts')][0]['newText'] += ' as old'
        result = {'changes': changes}
    else:
        result = None"#,
        );
    fs::write(
        f.home.join("providers.json"),
        json!([{
            "language":"typescript", "tsserver": true, "command":"python3", "args":["-c",server],
            "options":{"preferences":{"quotePreference":"single"}}
        }])
        .to_string(),
    )
    .unwrap();
    f
}

#[test]
fn typescript_reexport_approval_covers_downstream_files() {
    let f = reexport_fixture();
    let plan = success(f.rename(&["old", "updated", "--preview", "--from", "a.ts", "--json"]));
    assert_eq!(plan["summary"]["edits"], 4);
    assert_eq!(plan["outcome"], "approval_required");
    assert!(plan.get("initial_typescript_edit").is_none());
    let consumer = f.root.join("c.ts");
    assert_eq!(
        fs::read_to_string(&consumer).unwrap(),
        "import {old} from './b'; old();"
    );
    fs::write(&consumer, "import {old} from './b'; old(); // changed").unwrap();
    let stale = f.apply(plan["token"].as_str().unwrap());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale preview"));
    let fresh = f.mcp(
        json!({"op":"rename","file":"a.ts","line":1,"column":14,"new_name":"updated"}),
        false,
    );
    assert_eq!(fresh["review"]["locations"]["c.ts"], json!(["1:9", "1:26"]));
    let applied = f.mcp(json!({"op":"apply","token":fresh["token"]}), false);
    assert_eq!(applied["verification"]["matches_plan"], true);
    assert_eq!(
        fs::read_to_string(&consumer).unwrap(),
        "import {updated} from './b'; updated(); // changed"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("b.ts")).unwrap(),
        "export {updated} from './a';"
    );
}

#[test]
fn typescript_reexport_retry_rejects_unsafe_or_inconsistent_edits() {
    let f = reexport_fixture();
    let reject = |new: &str, expected: &str| {
        let out = f.rename(&["old", new, "--preview", "--from", "a.ts", "--json"]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains(expected),
            "{new}: {error}"
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("token"));
    };
    let failed = success(f.rename(&["old", "exhausted", "--preview", "--from", "a.ts", "--json"]));
    assert_eq!(failed["outcome"], "unavailable");
    assert!(failed["unavailable"][0]
        .as_str()
        .unwrap()
        .contains("out of memory"));
    assert!(failed.get("token").is_none());
    reject("missing", "omitted a document");
    reject("incomplete", "omitted an import use");
    reject("complex", "non-identifier edit refused");
    reject("outside", "unsafe edit path");
    reject("class", "reserved TypeScript name");
    fs::write(f.root.join("b.ts"), "export {old as stable} from './a';").unwrap();
    reject("updated", "expected an unaliased TypeScript export");
    fs::write(
        f.root.join("b.ts"),
        "export {old} from './a'; export const updated = 1;",
    )
    .unwrap();
    reject("updated", "collision");
    fs::write(f.root.join("other.ts"), "export const updated = 2;").unwrap();
    fs::write(
        f.root.join("b.ts"),
        "export {old} from './a'; export * from './other';",
    )
    .unwrap();
    reject("updated", "star export collision");
    fs::write(f.root.join("b.ts"), "export {old} from './a';").unwrap();
    fs::write(
        f.root.join("bridge.ts"),
        "export * from './b'; export const updated = 2;",
    )
    .unwrap();
    for (consumer, reason) in [
        (
            "import {old} from './bridge'; old();",
            "unproven TypeScript re-export chain",
        ),
        (
            "import * as api from './b'; console.log(api.old, api.old, api.old);",
            "omitted a namespace use",
        ),
        (
            "import {old} from './b'; old(); const updated = 2;",
            "collision",
        ),
        (
            "import {old} from './b'; old(); function f(updated: number) {}",
            "collision",
        ),
        (
            "import {old} from './b'; older();",
            "complete TypeScript identifiers",
        ),
        (
            "import {old} from './b'; const data = {old};",
            "shorthand edit refused",
        ),
        (
            "import {old} from './b'; const f = (old: number) => old;",
            "unproven TypeScript retry edit",
        ),
        ("import * as old from './b'; old.old();", "namespace alias"),
        ("import {old as old} from './b';", "explicit import alias"),
        ("export {old as old} from './b';", "explicit export alias"),
    ] {
        fs::write(f.root.join("c.ts"), consumer).unwrap();
        reject("updated", reason);
    }
    assert_eq!(
        fs::read_to_string(f.root.join("a.ts")).unwrap(),
        "export const old = 1;"
    );
}

#[test]
fn typescript_reexport_qualified_type_uses() {
    let f = reexport_fixture();
    fs::write(f.root.join("a.ts"), "export type  old = number;").unwrap();
    fs::write(
        f.root.join("c.ts"),
        "import type * as api from './b'; type T = api.old | api.old;",
    )
    .unwrap();
    let plan = success(f.rename(&["old", "updated", "--preview", "--from", "a.ts", "--json"]));
    assert_eq!(plan["summary"]["edits"], 4);
    assert_eq!(plan["outcome"], "approval_required");
}

#[test]
fn hybrid_review_replaces_only_the_latest_plan_across_cli_and_mcp() {
    let f = Fixture::new();
    let preview = || {
        success(f.rename(&[
            "old",
            "updated",
            "--preview",
            "--from",
            "a.ts",
            "--provider",
            "python3",
            "--hybrid",
            "--json",
        ]))
    };
    let edits = json!({"op":"edit","hybrid":true,"edits":[
        {"file":"a.ts","line":1,"column":13,"old":"old","new":"updated"},
        {"file":"a.ts","line":1,"column":19,"old":"old","new":"updated"},
        {"file":"a.ts","line":2,"column":1,"old":"old","new":"updated"}
    ]});
    f.mcp(edits.clone(), true);
    let native = preview();
    assert_eq!(native["summary"]["edits"], 2);
    let evidence = f.mcp(
        json!({"op":"references","name":"old","cross_check":true,"limit":10}),
        false,
    );
    assert!(evidence["cross_check"]["text_hits"].as_u64().unwrap() >= 5);
    let batch = f.mcp(edits.clone(), false);
    assert_eq!(batch["summary"]["edits"], 3);
    assert!(!f.apply(native["token"].as_str().unwrap()).status.success());
    let latest = f.mcp(edits.clone(), false);
    assert_ne!(batch["token"], latest["token"]);
    f.mcp(json!({"op":"apply","token":batch["token"]}), true);
    let mut invalid = edits.clone();
    invalid["edits"][0]["column"] = json!(14);
    f.mcp(invalid, true);
    f.mcp(json!({"op":"apply","token":latest["token"]}), true);
    let mut different = edits.clone();
    for site in different["edits"].as_array_mut().unwrap() {
        site["new"] = json!("different");
    }
    f.mcp(different, true);
    let refused = preview();
    f.mcp(json!({"op":"decline","hybrid":true}), false);
    assert!(!f.apply(refused["token"].as_str().unwrap()).status.success());
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
    let plan = f.mcp(edits, false);
    let token = plan["token"].as_str().unwrap();
    assert_eq!(success(f.apply(token))["outcome"], "verified");
    assert!(!f.apply(token).status.success());
    assert_eq!(
        fs::read_to_string(f.root.join("a.ts")).unwrap(),
        "\"😀\"; const updated = updated; // old\r\nupdated('old');\r\n"
    );
}

#[test]
fn hybrid_keeps_ordinary_plans_independent_and_recovers_after_lookup_failure() {
    let f = Fixture::new();
    let ordinary = f.preview();
    let plan = f.mcp(
        json!({"op":"rename","name":"old","new_name":"updated","hybrid":true}),
        false,
    );
    assert_ne!(ordinary["token"], plan["token"]);
    assert!(!f
        .rename(&[
            "old",
            "updated",
            "--from",
            "missing.ts",
            "--preview",
            "--hybrid"
        ])
        .status
        .success());
    assert!(!f.apply(plan["token"].as_str().unwrap()).status.success());
    let batch = success(
        f.cmd()
            .arg("edit")
            .arg(&f.root)
            .args([
                r#"[{"file":"a.ts","line":1,"column":13,"old":"old","new":"updated"}]"#,
                "--preview",
                "--hybrid",
                "--json",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(batch["outcome"], "approval_required");
    assert!(f
        .cmd()
        .arg("decline")
        .arg(&f.root)
        .arg("--hybrid")
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.apply(batch["token"].as_str().unwrap()).status.success());
    assert!(f
        .apply(ordinary["token"].as_str().unwrap())
        .status
        .success());
}

#[test]
fn hybrid_invalid_symbol_request_revokes_the_previous_approval() {
    let f = Fixture::new();
    let plan = f.mcp(
        json!({"op":"rename","name":"old","new_name":"updated","hybrid":true}),
        false,
    );
    f.mcp(json!({"op":"rename","file":"a.ts","line":1,"column":13,"new_name":"updated","hybrid":true}),true);
    assert!(!f.apply(plan["token"].as_str().unwrap()).status.success());
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
}

#[test]
fn hybrid_batch_rejects_a_mismatched_daemon_token_and_display() {
    let f = Fixture::new();
    f.mcp(
        json!({"op":"rename","name":"old","new_name":"updated","hybrid":true}),
        false,
    );
    let request = |column| {
        json!({"op":"edit","hybrid":true,"edits":[
            {"file":"a.ts","line":1,"column":column,"old":"old","new":"updated"}
        ]})
    };
    let mut other = f.mcp(request(19), false);
    let plan = f.mcp(request(13), false);
    other["token"] = plan["token"].clone();
    let mut wrong_location = plan.clone();
    wrong_location["review"]["locations"]["a.ts"][0] = json!("1:19");
    assert!(f.cmd().arg("stop").output().unwrap().status.success());
    let responder = stale_daemon(&f, vec![other, wrong_location, plan.clone()]);
    for (i, column) in [19, 13, 13].into_iter().enumerate() {
        if i == 2 {
            fs::write(f.root.join("a.ts"), format!("{SOURCE}// changed")).unwrap();
        }
        let q = request(column);
        let response = f
            .cmd()
            .arg("edit")
            .arg(&f.root)
            .arg(q["edits"].to_string())
            .args(["--hybrid", "--preview", "--json"])
            .output()
            .unwrap();
        assert!(!response.status.success());
        let token = plan["token"].as_str().unwrap();
        assert!(!String::from_utf8_lossy(&response.stderr).contains(token));
        assert!(!String::from_utf8_lossy(&response.stdout).contains(token));
        assert!(!f.mcp(q, true).as_str().unwrap().contains(token));
    }
    responder.join().unwrap();
}

#[test]
fn rejected_hybrid_options_still_invalidate_approval() {
    let f = Fixture::new();
    let edits = json!([{"file":"a.ts","line":1,"column":13,"old":"old","new":"updated"}]);
    for option in ["--watch", "--reuse-lsp"] {
        let plan = f.mcp(
            json!({"op":"rename","name":"old","new_name":"updated","hybrid":true}),
            false,
        );
        let rejected = f
            .cmd()
            .arg("edit")
            .arg(&f.root)
            .arg(edits.to_string())
            .args(["--hybrid", "--preview", option])
            .output()
            .unwrap();
        assert!(!rejected.status.success());
        assert!(
            !f.apply(plan["token"].as_str().unwrap()).status.success(),
            "{option}"
        );
    }
    assert_eq!(fs::read_to_string(f.root.join("a.ts")).unwrap(), SOURCE);
}

#[test]
fn hybrid_reexport_preview_tracks_the_verified_downstream_plan() {
    let f = reexport_fixture();
    let plan = success(f.rename(&[
        "old",
        "updated",
        "--preview",
        "--from",
        "a.ts",
        "--hybrid",
        "--json",
    ]));
    assert_eq!(plan["review"]["checks"]["file_hashes"], 3);
    assert_eq!(plan["review"]["checks"]["edit_positions"], 4);
    assert!(plan["review"]["parser"].is_object());
    assert_eq!(plan["review"]["locations"]["c.ts"], json!(["1:9", "1:26"]));
    f.mcp(json!({"op":"decline","hybrid":true}), false);
    assert!(!f.apply(plan["token"].as_str().unwrap()).status.success());
    let fresh = f.mcp(
        json!({"op":"rename","name":"old","new_name":"updated","file":"a.ts","hybrid":true}),
        false,
    );
    assert_ne!(plan["token"], fresh["token"]);
    assert_eq!(
        success(f.apply(fresh["token"].as_str().unwrap()))["outcome"],
        "verified"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("c.ts")).unwrap(),
        "import {updated} from './b'; updated();"
    );
}
