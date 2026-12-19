"""Live semantic smoke tests. All source and daemon state is disposable."""

import json, os, subprocess, tempfile, time
from pathlib import Path

binary = Path(os.environ.get("BIN", "target/release/astlynx")).resolve()
samples = {
    "main.ts": "export function leaf(): number { return 7; }\nfunction topLevel() { return leaf(); }\n",
    "main.tsx": "function leaf() { return <div/>; }\nfunction App() { return leaf(); }\n",
    "main.js": "function leaf() { return 7; }\nfunction topLevel() { return leaf(); }\n",
    "main.jsx": "function leaf() { return <div/>; }\nfunction App() { return leaf(); }\n",
    "main.py": "def leaf() -> int: return 7\ndef top_level(): return leaf()\n",
    "src/lib.rs": "pub fn leaf() -> i32 { 7 }\npub fn top_level() -> i32 { leaf() }\n",
    "Sample.cs": "public class Sample { public static int leaf() => 7;\npublic static int TopLevel() => leaf(); }\n",
}


def cli(*args):
    return json.loads(
        subprocess.check_output([binary, *map(str, args), "--json"], text=True)
    )


def run(root, file, source):
    path = root / file
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source)
    if file.endswith("rs"):
        (root / "Cargo.toml").write_text(
            '[package]\nname="sample"\nversion="0.1.0"\nedition="2021"\n'
        )
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline"], cwd=root, check=True
        )
    if file.endswith("cs"):
        (root / "Sample.csproj").write_text(
            '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>'
        )
        subprocess.run(
            ["dotnet", "restore", "-v:q", "-p:NuGetAudit=false"], cwd=root, check=True
        )
    col = source.splitlines()[1].index("leaf") + 1
    assert cli("definitions", root, "leaf")["items"][0]["line"] == 1
    assert cli("callers", root, "leaf")["items"][0]["line"] == 2
    start = time.monotonic()
    v = cli("lsp", root, file, 2, col, "definition")
    print(file, round(time.monotonic() - start, 2), v, flush=True)
    assert (
        v.get("result")
        and path.name in str(v["result"])
        and '"line": 0' in json.dumps(v["result"])
    ), v
    requests = [
        ("initialize", {"protocolVersion": "2025-06-18"}),
        ("tools/list", {}),
        (
            "tools/call",
            {
                "name": "astlynx",
                "arguments": {
                    "op": "lsp",
                    "root": str(root),
                    "file": file,
                    "method": "references",
                    "line": 2,
                    "column": col,
                },
            },
        ),
    ]
    payload = "".join(
        json.dumps(dict(id=i, jsonrpc="2.0", method=m, params=p)) + "\n"
        for i, (m, p) in enumerate(requests)
    )
    out = subprocess.check_output([binary, "mcp"], text=True, input=payload)
    replies = [json.loads(line)["result"] for line in out.splitlines()]
    assert replies[0]["serverInfo"]["name"] == "astlynx"
    assert replies[1]["tools"][0]["name"] == "astlynx"
    ref = json.loads(replies[2]["content"][0]["text"])
    print("MCP references", file, ref, flush=True)
    assert ref.get("result") and '"line": 1' in json.dumps(ref["result"])
    preview = cli("rename", root, file, 2, col, "renamed")
    print("preview", file, preview.get("unavailable", "OK"), flush=True)
    assert "token" in preview, preview
    assert path.read_text() == source
    if file == "main.ts":
        path.write_text(source + "// changed\n")
        result = subprocess.run(
            [binary, "apply", root, preview["token"]], capture_output=True, text=True
        )
        assert result.returncode and "stale" in result.stderr
        fresh = cli("rename", root, file, 2, col, "renamed")
        cli("apply", root, fresh["token"])
        assert path.read_text().count("renamed") == 2
        print("stale refusal and fresh apply OK", flush=True)
        path.write_text('const answer: number = "wrong";\n')
        diag = cli("lsp", root, file, 1, 1, "diagnostics")
        print("diagnostics", diag, flush=True)
        assert "2322" in str(diag["result"])
    else:
        cli("apply", root, preview["token"])
        assert path.read_text().count("renamed") == 2


def reexports(project):
    project.mkdir()
    (project / "tsconfig.json").write_text('{"compilerOptions":{"moduleResolution":"node"}}')
    sources = {
        "impl.ts": "export function act() { return 7; }",
        "first.ts": "export {act, act as stable} from './impl';",
        "second.ts": "export {act, stable} from './first';",
        "use.ts": "import {act, act as local, stable} from './second'; act(); local(); stable();",
        "namespace.ts": "import * as api from './second'; api.act(); api.stable();",
        "unrelated.ts": "export function act() {}",
    }
    for name, text in sources.items():
        (project / name).write_text(text)
    args = ("rename", project, "act", "perform", "--preview", "--from", "impl.ts")
    for extra, reason in [
        (" const perform = 2;", "collision"),
        (" const obj = {act};", "shorthand"),
    ]:
        (project / "use.ts").write_text(sources["use.ts"] + extra)
        failure = subprocess.run([binary, *args], capture_output=True, text=True)
        assert failure.returncode and reason in failure.stderr, failure
    (project / "use.ts").write_text(sources["use.ts"])
    preview = cli(*args)
    assert preview["summary"]["edits"] == 8, preview
    assert all((project / name).read_text() == text for name, text in sources.items())
    applied = cli("apply", project, preview["token"])
    assert applied["verification"]["matches_plan"], applied
    expected = {
        "impl.ts": "export function perform() { return 7; }",
        "first.ts": "export {perform, perform as stable} from './impl';",
        "second.ts": "export {perform, stable} from './first';",
        "use.ts": "import {perform, perform as local, stable} from './second'; perform(); local(); stable();",
        "namespace.ts": "import * as api from './second'; api.perform(); api.stable();",
        "unrelated.ts": sources["unrelated.ts"],
    }
    for name, text in expected.items():
        assert (project / name).read_text() == text, name
    print("TypeScript re-export chain, aliases and refusals OK", flush=True)


with tempfile.TemporaryDirectory() as temp:
    tmp = Path(temp).resolve()
    os.environ["ASTLYNX_HOME"] = str(tmp / "db")
    failed = []
    try:
        if not os.getenv("ONLY") or os.getenv("ONLY") == "main.ts":
            reexports(tmp / "reexports")
            project = tmp / "imports"
            project.mkdir()
            (project / "tsconfig.json").write_text(
                '{"compilerOptions":{"moduleResolution":"node"}}'
            )
            (project / "impl.ts").write_text("export function act() {}")
            (project / "main.ts").write_text("import { act } from './impl'\nact()")
            # Force a cold configured project. A syntax-only worker returns
            # main.ts at the import site, even though the result is nonempty.
            for i in range(250):
                (project / f"extra{i}.ts").write_text(
                    f"export interface Item{i} {{ value: string }}"
                )
            resolved = cli("lsp", project, "main.ts", 2, 1, "definition")
            assert resolved["result"][0]["uri"].endswith("/impl.ts"), resolved
            refs = cli("lsp", project, "main.ts", 2, 1, "references")
            assert any(loc["uri"].endswith("/impl.ts") for loc in refs["result"]), refs
            print("cross-file definition and references OK", flush=True)
        for i, (file, source) in enumerate(samples.items()):
            if os.getenv("ONLY") and os.getenv("ONLY") not in file:
                continue
            try:
                run(tmp / str(i), file, source)
            except Exception as e:
                print(file, "FAILED", repr(e), flush=True)
                failed.append(file)
    finally:
        subprocess.run([binary, "stop"], check=True)
    assert not failed, failed
