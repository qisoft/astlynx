use super::*;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

fn site(file: &str, line: usize, column: usize) -> Value {
    json!({"file":file,"line":line,"column":column,"old":"old","new":"longer"})
}

pub(super) fn mcp(s: &Sandbox, args: Value, failed: bool) -> Value {
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"astlynx","arguments":args
    }});
    if args.is_null() {
        req["method"] = json!("tools/list");
    } else {
        req["params"]["arguments"]["root"] = json!(s.root);
    }
    writeln!(child.stdin.take().unwrap(), "{req}").unwrap();
    let reply: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    let result = &reply["result"];
    if args.is_null() {
        return result["tools"][0]["inputSchema"]["properties"].clone();
    }
    assert_eq!(result["isError"], failed, "{reply}");
    let body = result["content"][0]["text"].as_str().unwrap();
    if failed || args["format"] == "text" {
        return json!(body);
    }
    serde_json::from_str(body).unwrap()
}

fn rejected(s: &Sandbox, op: &str, input: &str) {
    let out = s.cmd().arg(op).arg(&s.root).arg(input).output().unwrap();
    assert!(!out.status.success(), "accepted {input}");
    assert!(out.stdout.is_empty());
}

#[test]
fn cli_preview_and_mcp_apply_use_original_utf16_positions() {
    let s = Sandbox::new();
    let a = s.root.join("a.ts");
    let source = "\"😀\"; old(old); // old\r\nold()\r\n";
    s.write("a.ts", source);
    s.write("b.ts", "old(); old()");
    fs::set_permissions(&a, fs::Permissions::from_mode(0o750)).unwrap();
    let inode = a.metadata().unwrap().ino();
    let edits = json!([
        site("b.ts", 1, 8),
        site("a.ts", 2, 1),
        site("a.ts", 1, 11),
        site("a.ts", 1, 7)
    ]);
    let mut child = s
        .cmd()
        .arg("edit")
        .arg(&s.root)
        .args(["-", "--preview", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{edits}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["edits"], edits);
    assert_eq!(plan["summary"]["edits"], 4);
    assert_eq!(
        plan["review"]["locations"]["a.ts"],
        json!(["1:7", "1:11", "2:1"])
    );
    let token = &plan["token"];
    let preview = mcp(
        &s,
        json!({"op":"edit","edits":edits,"format":"text"}),
        false,
    );
    assert!(preview.as_str().unwrap().contains(token.as_str().unwrap()));
    assert_eq!(fs::read_to_string(&a).unwrap(), source);
    assert_eq!(a.metadata().unwrap().ino(), inode);
    s.stop();
    let result = mcp(&s, json!({"op":"apply","token":token}), false);
    assert_eq!(result["verification"]["matches_plan"], true);
    assert_eq!(result["changed"].as_array().unwrap().len(), 2);
    assert_eq!(
        fs::read_to_string(&a).unwrap(),
        "\"😀\"; longer(longer); // old\r\nlonger()\r\n"
    );
    assert_ne!(a.metadata().unwrap().ino(), inode);
    assert_eq!(a.metadata().unwrap().mode() & 0o777, 0o750);
    assert_eq!(
        fs::read_to_string(s.root.join("b.ts")).unwrap(),
        "old(); longer()"
    );
    rejected(&s, "apply", token.as_str().unwrap());
}

#[test]
fn mcp_schema_preview_and_cli_apply_shorter_identifiers() {
    let s = Sandbox::new();
    s.write("a.ts", "old(old)");
    let schema = mcp(&s, Value::Null, false);
    assert!(schema["op"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("edit")));
    assert_eq!(schema["edits"]["maxItems"], astlynx::MAX_EDITS);
    assert_eq!(schema["edits"]["items"]["additionalProperties"], false);
    let mut edits = json!([site("a.ts", 1, 1), site("a.ts", 1, 5)]);
    for entry in edits.as_array_mut().unwrap() {
        entry["new"] = json!("x");
    }
    let preview = mcp(&s, json!({"op":"edit","preview":true,"edits":edits}), false);
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), "old(old)");
    let applied = s.get("apply", preview["token"].as_str().unwrap());
    assert_eq!(applied["verification"]["matches_plan"], true);
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), "x(x)");
}

#[test]
fn rejects_partial_invalid_mixed_duplicate_and_unbounded_edits() {
    let s = Sandbox::new();
    let source = "old(old)\n😀old\n$old old_ old2 old\u{301} old\u{200D}\n";
    s.write("a.ts", source);
    let first = site("a.ts", 1, 1);
    for (line, col) in [
        (0, 1),
        (1, 0),
        (1, 2),
        (1, 3),
        (1, 4),
        (1, 10),
        (2, 2),
        (3, 2),
        (3, 6),
        (3, 11),
        (3, 16),
        (3, 21),
        (9, 1),
    ] {
        rejected(
            &s,
            "edit",
            &json!([first, site("a.ts", line, col)]).to_string(),
        );
    }
    for (key, value) in [
        ("old", json!("other")),
        ("new", json!("x")),
        ("root", json!(s.root)),
        ("line", json!(1.5)),
        ("line", json!(u64::MAX)),
        ("column", json!("5")),
        ("op", json!("apply")),
        ("end", json!(8)),
    ] {
        let mut other = site("a.ts", 1, 5);
        other[key] = value;
        rejected(&s, "edit", &json!([first, other]).to_string());
    }
    for name in ["", "old", "7up", "a b", "a.b", "x\ny", &"x".repeat(129)] {
        let mut bad = first.clone();
        bad["new"] = json!(name);
        rejected(&s, "edit", &json!([bad]).to_string());
    }
    for bad in [
        json!([]),
        json!([first, first]),
        json!([first, null]),
        json!([{}]),
        json!(vec![&first; astlynx::MAX_EDITS + 1]),
        json!((0..65)
            .map(|i| site(&format!("{i}.ts"), 1, 1))
            .collect::<Vec<_>>()),
    ] {
        rejected(&s, "edit", &bad.to_string());
    }
    rejected(
        &s,
        "edit",
        r#"[{"file":"a.ts","line":2,"line":1,"column":1,"old":"old","new":"x"}]"#,
    );
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), source);
}

#[test]
fn rejects_text_and_partial_escaped_identifiers() {
    let s = Sandbox::new();
    let source = "old();\n\"old\";\n// old\nold\\u0061();\n/old/;\n";
    s.write("a.ts", source);
    for (line, col) in [(2, 2), (3, 4), (4, 1), (5, 2)] {
        let edits = json!([site("a.ts", 1, 1), site("a.ts", line, col)]);
        rejected(&s, "edit", &edits.to_string());
        mcp(&s, json!({"op":"edit","edits":edits}), true);
    }
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), source);
}

#[test]
fn rejects_aliases_escapes_and_unsafe_or_unindexed_files() {
    let s = Sandbox::new();
    s.write("a.ts", "old()");
    s.write("b.txt", "old()");
    s.write("binary.ts", "old()\0");
    fs::write(s.root.join("bad.ts"), [0xff]).unwrap();
    s.write("ignored.ts", "old()");
    s.write(".gitignore", "ignored.ts\n");
    s.write("private.ts", "old()");
    fs::set_permissions(s.root.join("private.ts"), fs::Permissions::from_mode(0o444)).unwrap();
    fs::File::create(s.root.join("huge.ts"))
        .unwrap()
        .set_len(2_097_153)
        .unwrap();
    let outside = s.dir.path().join("outside.ts");
    fs::write(&outside, "old()").unwrap();
    symlink(&outside, s.root.join("link.ts")).unwrap();
    symlink(s.dir.path(), s.root.join("dir")).unwrap();
    fs::hard_link(&outside, s.root.join("alias.ts")).unwrap();
    for file in [
        "../outside.ts",
        "./a.ts",
        "dir/../a.ts",
        "dir//outside.ts",
        "dir/outside.ts",
        outside.to_str().unwrap(),
        "link.ts",
        "alias.ts",
        "b.txt",
        "binary.ts",
        "bad.ts",
        "ignored.ts",
        "huge.ts",
        "private.ts",
        "missing.ts",
    ] {
        rejected(
            &s,
            "edit",
            &json!([site("a.ts", 1, 1), site(file, 1, 1)]).to_string(),
        );
    }
    assert_eq!(fs::read_to_string(outside).unwrap(), "old()");
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), "old()");
}

#[test]
fn all_targets_must_match_before_preview_and_again_before_apply() {
    let s = Sandbox::new();
    let edits = json!([site("a.ts", 1, 1), site("z.ts", 1, 1)]);
    s.write("a.ts", "old()");
    s.write("z.ts", "bad()");
    rejected(&s, "edit", &edits.to_string());
    s.write("z.ts", "old()");
    let preview = s.get("edit", &edits.to_string());
    let token = preview["token"].as_str().unwrap();
    let file = s.root.join("z.ts");
    let other = s.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    let wrong = s
        .cmd()
        .arg("apply")
        .arg(&other)
        .arg(token)
        .output()
        .unwrap();
    assert!(!wrong.status.success());
    s.write("z.ts", "old[]");
    rejected(&s, "apply", token);
    assert_eq!(fs::read_to_string(&file).unwrap(), "old[]");
    s.write("z.ts", "old()");
    fs::hard_link(&file, other.join("alias.ts")).unwrap();
    rejected(&s, "apply", token);
    fs::remove_file(other.join("alias.ts")).unwrap();
    fs::write(s.dir.path().join("state").join(token), "{}").unwrap();
    rejected(&s, "apply", token);
    for f in ["a.ts", "z.ts"] {
        assert_eq!(fs::read_to_string(s.root.join(f)).unwrap(), "old()");
    }
}

#[test]
fn batch_never_applies_and_edit_rejects_mixed_operations() {
    let s = Sandbox::new();
    s.write("a.ts", "old()");
    let edits = json!([site("a.ts", 1, 1)]);
    let plan = s.get("edit", &edits.to_string());
    let token = &plan["token"];
    let result = mcp(
        &s,
        json!({"op":"batch","queries":[
            {"op":"edit","edits":edits},{"op":"apply","token":token}
        ]}),
        false,
    );
    for index in 0..2 {
        assert!(result["results"][index]["error"].is_string());
    }
    for args in [
        json!({"op":"edit","edits":edits,"preview":false}),
        json!({"op":"edit","edits":edits,"apply":true}),
        json!({"op":"edit","edits":edits,"watch":true}),
        json!({"op":"edit","edits":edits,"token":token}),
        json!({"op":"edit","edits":edits,"name":"old"}),
        json!({"op":"apply","edits":edits,"token":token}),
        json!({"op":"rename","edits":edits,"file":"a.ts","line":1,"column":1,"new_name":"x"}),
    ] {
        mcp(&s, args, true);
    }
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), "old()");
}

#[test]
fn ambiguous_and_oversized_mcp_frames_cannot_trigger_apply() {
    let s = Sandbox::new();
    s.write("a.ts", "old()");
    let token = s.get("edit", &json!([site("a.ts", 1, 1)]).to_string())["token"].clone();
    let apply = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"astlynx","arguments":{"op":"apply","root":s.root,"token":token}
    }})
    .to_string();
    let mut child = s
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        apply.replace(r#""op":"apply""#, r#""op":"edit","op":"apply""#)
    )
    .unwrap();
    writeln!(input, "{apply}{}", " ".repeat(1024 * 1024)).unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":3,"method":"ping"})).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    let replies: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(fs::read_to_string(s.root.join("a.ts")).unwrap(), "old()");
}
