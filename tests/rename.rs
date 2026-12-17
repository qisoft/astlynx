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
        result = {'defaultBehavior': True}
    elif msg['method'] == 'textDocument/rename':
        def edit(col):
            return {'range': {'start': {'line': 0, 'character': col},
                              'end': {'line': 0, 'character': col + 3}},
                    'newText': msg['params']['newName']}
        result = {'documentChanges': [{'textDocument': msg['params']['textDocument'],
                                       'edits': [edit(18), edit(12)]}]}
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
    let mut child = f
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"astlynx","arguments":{"root":f.root,"op":"rename","file":"a.ts",
            "line":1,"column":13,"new_name":"updated","provider":"python3"}
    }});
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let reply: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    let mcp: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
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
