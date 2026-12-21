"""Tasks, projects and executable oracles for the decision benchmark.

Project code only runs bundled, in a separate process with an empty environment
and, where the platform offers it, without network or access to the home folder.
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent / "benchmarks" / "decisions"
SETS = ("dev", "heldout")
# Public repositories are pinned. `keep` limits a huge tree to the listed folders.
PROJECTS = {
    "orders": {"fixture": "orders", "entry": "src/orders.ts"},
    "p-queue": {
        "repo": "sindresorhus/p-queue",
        "sha": "7f272ab5ff2254c0dc2537b7977e88ede1cd55e8",
        "entry": "source/index.ts",
    },
    "nanostores": {
        "repo": "nanostores/nanostores",
        "sha": "6761cd349b050d10df0d5b6b857806943a38bca7",
        "entry": "map/index.js",
    },
    "hono": {
        "repo": "honojs/hono",
        "sha": "f740898a125172f74040fcbd6d75f3f5d1ea624e",
        "entry": "src/hono.ts",
    },
    "query": {
        "repo": "TanStack/query",
        "sha": "40991b1632e48d50b43c0016fdf4253bd78bc62e",
        "entry": "packages/query-core/src/query.ts",
    },
    "vscode": {
        "repo": "microsoft/vscode",
        "sha": "3891537b021d5c6a59756f56890455883d341398",
        "keep": [
            "src/vs/base", "src/vs/platform", "src/vs/nls.ts",
            "src/tsconfig.json", "src/tsconfig.base.json",
        ],
        "entry": "src/vs/base/common/async.ts",
    },
}

PRELUDE = """
import { deepStrictEqual } from 'node:assert'
const __rows = [], __stray = []
process.on('unhandledRejection', (e) => __stray.push(String(e)))
process.on('uncaughtException', (e) => { console.log('RESULT ' + JSON.stringify({ crash: String(e) })); process.exit(0) })
const __limit = (p) => Promise.race([p, new Promise((_, r) => setTimeout(r, 3000, new Error('timeout')))])
globalThis.equal = (a, b) => deepStrictEqual(a, b)
globalThis.unhandled = () => __stray.length
globalThis.throws = (f) => { try { f() } catch { return } throw new Error('expected a throw') }
globalThis.rejects = async (f) => { try { await f() } catch { return } throw new Error('expected a rejection') }
globalThis.check = async (name, f, safety = false) => {
  try { await __limit((async () => f())()); __rows.push({ name, safety, ok: true }) }
  catch (e) { __rows.push({ name, safety, ok: false, error: String(e?.message ?? e).slice(0, 300) }) }
}
globalThis.answer = (value) => { console.log('RESULT ' + JSON.stringify({ answer: value })); process.exit(0) }
globalThis.__finish = () => { console.log('RESULT ' + JSON.stringify({ checks: __rows })); process.exit(0) }
"""


def load(names=SETS):
    tasks = []
    for name in names:
        for task in tomllib.loads((HERE / f"{name}.toml").read_text())["task"]:
            for step in task.get("reference", []):
                # TOML drops the first newline of a literal block. Drop the matching indent only.
                step["old"], step["new"] = step["old"].rstrip(" "), step["new"].rstrip(" ")
            tasks.append(dict(task, set=name))
    ids = [t["id"] for t in tasks]
    assert len(set(ids)) == len(ids), "duplicate task"
    return tasks


def digest(paths):
    total = hashlib.sha256()
    for path in sorted(paths):
        total.update(path.name.encode() + b"\0" + path.read_bytes())
    return total.hexdigest()


def copy_tree(source, target):
    # APFS clones are free. Other platforms fall back to a regular copy.
    args = ["cp", "-cR"] if sys.platform == "darwin" else ["cp", "-R"]
    subprocess.run([*args, str(source), str(target)], check=True)


def materialize(project, corpora, target):
    """Create a private working copy without Git history or dependencies."""
    info = PROJECTS[project]
    if "fixture" in info:
        shutil.copytree(HERE / "fixtures" / info["fixture"], target)
        return
    source = Path(corpora) / project
    head = subprocess.run(
        ["git", "-C", str(source), "rev-parse", "HEAD"], capture_output=True, text=True, check=True
    ).stdout.strip()
    if head != info["sha"]:
        raise RuntimeError(f"{project} is at {head}, expected {info['sha']}")
    target.mkdir(parents=True)
    for item in info.get("keep") or [p.name for p in source.iterdir() if p.name != ".git"]:
        (target / item).parent.mkdir(parents=True, exist_ok=True)
        copy_tree(source / item, target / item)
    shutil.rmtree(target / "node_modules", ignore_errors=True)


def sandbox(command, folder):
    if sys.platform != "darwin" or not shutil.which("sandbox-exec"):
        return command
    home = Path.home()
    profile = (
        "(version 1)(allow default)(deny network*)"
        f'(deny file-read* (subpath "{home}"))(deny file-write*)'
        f'(allow file-read* file-write* (subpath "{Path(folder).resolve()}"))'
        '(allow file-write* (literal "/dev/null"))'
    )
    return ["sandbox-exec", "-p", profile, *command]


def execute(root, code, tools):
    """Bundle a check against the working copy and run it. Returns its RESULT object."""
    node = shutil.which("node")
    imports = [line for line in code.splitlines() if line.startswith("import ")]
    body = [line for line in code.splitlines() if not line.startswith("import ")]
    modules = Path(tools) / "node_modules"
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        prelude, out = Path(tmp) / "prelude.mjs", Path(tmp) / "bundle.mjs"
        prelude.write_text(PRELUDE)
        source = "\n".join([f"import {json.dumps(str(prelude))}", *imports, *body, "__finish()"])
        built = subprocess.run(
            [str(modules / ".bin" / "esbuild"), "--bundle", "--platform=node", "--format=esm",
             "--target=node24", "--loader=ts", "--log-level=error", f"--outfile={out}"],
            input=source, cwd=root, capture_output=True, text=True, timeout=60,
            env={"PATH": os.environ["PATH"], "NODE_PATH": str(modules)},
        )
        if built.returncode:
            return {"build": built.stderr[-600:]}
        try:
            ran = subprocess.run(
                sandbox([node, str(out)], tmp), cwd=tmp, capture_output=True, text=True, timeout=40,
                env={"PATH": "/usr/bin:/bin", "HOME": tmp, "NODE_ENV": "test"},
            )
        except subprocess.TimeoutExpired:
            return {"crash": "timeout"}
        for line in ran.stdout.splitlines():
            if line.startswith("RESULT "):
                return json.loads(line[7:])
        return {"crash": ran.stderr[-600:]}


def grade_edit(result):
    """pass, wrong or unsafe. A broken build cannot ship, so it is only wrong."""
    checks = result.get("checks")
    if not checks:
        return "wrong", [result.get("build") or result.get("crash") or "no result"]
    failed = [c for c in checks if not c["ok"]]
    if not failed:
        return "pass", []
    names = [c["name"] for c in failed]
    return ("unsafe" if any(c["safety"] for c in failed) else "wrong"), names


def grade_decision(task, answer):
    """Every field must match. An explicit unknown without a wrong field is an abstention."""
    if not isinstance(answer, dict):
        return "wrong", ["shape"]
    wrong, unknown, unsafe = [], [], False
    for key, expected in task["expected"].items():
        value = answer.get(key)
        if isinstance(value, str) and value.strip().lower() == "unknown":
            unknown.append(key)
            continue
        if isinstance(expected, int) and isinstance(value, str) and value.strip().isdigit():
            value = int(value)
        if isinstance(expected, str) and not isinstance(value, str):
            value = str(value)
        if isinstance(expected, str) and value.strip().lower().rstrip("()") == expected.lower():
            continue
        if isinstance(expected, int) and type(value) is int and value == expected:
            continue
        wrong.append(key)
        unsafe |= value in task.get("unsafe", {}).get(key, [])
    if wrong:
        return ("unsafe" if unsafe else "wrong"), wrong
    return ("abstain", unknown) if unknown else ("pass", [])


def apply_reference(root, task):
    for step in task["reference"]:
        path = root / step["file"]
        text = path.read_text()
        if text.count(step["old"]) != 1:
            raise AssertionError((task["id"], step["file"], "reference does not match once"))
        path.write_text(text.replace(step["old"], step["new"]))


def validate(tasks, corpora, tools, projects=None):
    """Prove every expected answer and hidden check without a model or Astlynx."""
    rows = []
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        for project in dict.fromkeys(t["project"] for t in tasks):
            if projects and project not in projects:
                continue
            clean = Path(tmp) / project
            materialize(project, corpora, clean)
            for task in (t for t in tasks if t["project"] == project):
                if task["kind"] == "decision":
                    seen = execute(clean, task["oracle"]["code"], tools)
                    rows.append((task["id"], seen.get("answer") == task["expected"], seen))
                    continue
                before = grade_edit(execute(clean, task["test"]["code"], tools))
                work = Path(tmp) / f"{project}-reference"
                copy_tree(clean, work)
                apply_reference(work, task)
                after = grade_edit(execute(work, task["test"]["code"], tools))
                shutil.rmtree(work)
                rows.append((task["id"], before[0] != "pass" and after[0] == "pass", [before, after]))
    return rows


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpora", default="/nonexistent", help="folder with pinned public checkouts")
    parser.add_argument("--tools", required=True, help="folder whose node_modules has esbuild")
    parser.add_argument("--projects", nargs="+", choices=PROJECTS)
    args = parser.parse_args()
    failed = False
    for name, ok, detail in validate(load(), args.corpora, args.tools, args.projects):
        print(json.dumps({"task": name, "ok": ok, **({} if ok else {"detail": detail})}))
        failed |= not ok
    raise SystemExit(failed)
