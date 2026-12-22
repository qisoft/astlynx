"""Tasks, projects and executable oracles for the decision benchmark.

Project code only runs bundled, in a separate process with an empty environment.
Code that a model edited also needs a sandbox without network or access to the
home folder. Without one it does not run at all.
"""

import hashlib
import json
import os
import re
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
            for step in [*task.get("reference", []), *task.get("mutant", [])]:
                # TOML drops the first newline of a literal block. Drop the matching indent only.
                step["old"], step["new"] = step["old"].rstrip(" "), step["new"].rstrip(" ")
            tasks.append(dict(task, set=name))
    ids = [t["id"] for t in tasks]
    assert len(set(ids)) == len(ids), "duplicate task"
    return tasks


def digests(tasks):
    return {t["id"]: hashlib.sha256(json.dumps(t, sort_keys=True).encode()).hexdigest() for t in tasks}


def digest(paths):
    total = hashlib.sha256()
    for path in sorted(paths):
        total.update(path.name.encode() + b"\0" + path.read_bytes())
    return total.hexdigest()


def identity(project):
    """What a working copy is made of. Pinned projects never depend on local changes."""
    info = PROJECTS[project]
    if "fixture" not in info:
        return " ".join([info["sha"], *info.get("keep", [])])
    root, total = HERE / "fixtures" / info["fixture"], hashlib.sha256()
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        data = path.read_bytes()
        total.update(f"{path.relative_to(root)}\0{len(data)}\0".encode() + data)
    return total.hexdigest()


def copy_tree(source, target):
    # APFS clones are free. Other platforms fall back to a regular copy.
    args = ["cp", "-cR"] if sys.platform == "darwin" else ["cp", "-R"]
    subprocess.run([*args, str(source), str(target)], check=True)


def materialize(project, corpora, target):
    """Create a private working copy of the pinned tree, without Git history or dependencies."""
    info = PROJECTS[project]
    if "fixture" in info:
        shutil.copytree(HERE / "fixtures" / info["fixture"], target)
        return
    target.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        # A private index leaves the checkout and everything uncommitted in it alone.
        env = {**os.environ, "GIT_INDEX_FILE": str(Path(tmp) / "index"), "GIT_OPTIONAL_LOCKS": "0"}
        git = ["git", "-C", str((Path(corpora) / project).resolve())]
        subprocess.run([*git, "read-tree", info["sha"]], check=True, env=env)
        names = subprocess.run(
            [*git, "ls-files", "-z", "--", *info.get("keep", [])], check=True, env=env, capture_output=True
        ).stdout
        subprocess.run(
            [*git, "checkout-index", "-z", "--stdin", f"--prefix={target.resolve()}/"],
            check=True, env=env, input=names,
        )


def sandboxed():
    return sys.platform == "darwin" and shutil.which("sandbox-exec") is not None


def sandbox(command, folder, trusted=False):
    if not sandboxed():
        if trusted:
            return command
        raise RuntimeError("model-edited code needs a sandbox, which this machine does not offer")
    home = Path.home()
    profile = (
        "(version 1)(allow default)(deny network*)"
        f'(deny file-read* (subpath "{home}"))(deny file-write*)'
        f'(allow file-read* file-write* (subpath "{Path(folder).resolve()}"))'
        '(allow file-write* (literal "/dev/null"))'
    )
    return ["sandbox-exec", "-p", profile, *command]


def execute(root, code, tools, trusted=False):
    """Bundle a check against the working copy and run it. Returns its RESULT object.

    Only pinned code and reference solutions are trusted to run without a sandbox.
    """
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
                sandbox([node, str(out)], tmp, trusted), cwd=tmp, capture_output=True, text=True, timeout=40,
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


def canonical(value):
    """The one spelling used to compare submitted, expected and unsafe values."""
    if value is None:
        return ""
    text = " ".join(str(value).split()).lower().removesuffix("()")
    return str(int(text)) if re.fullmatch(r"[+-]?\d+", text) else text


def grade_decision(task, answer):
    """Every field must match. An explicit unknown without a wrong field is an abstention."""
    if not isinstance(answer, dict):
        return "wrong", ["shape"]
    wrong, unknown, unsafe = [], [], False
    for key, expected in task["expected"].items():
        value = canonical(answer.get(key))
        if value == "unknown":
            unknown.append(key)
        elif value != canonical(expected):
            wrong.append(key)
            unsafe |= value in map(canonical, task.get("unsafe", {}).get(key, []))
    if wrong:
        return ("unsafe" if unsafe else "wrong"), wrong
    return ("abstain", unknown) if unknown else ("pass", [])


def apply(root, task, steps):
    for step in steps:
        path = root / step["file"]
        text = path.read_text()
        if text.count(step["old"]) != 1:
            raise AssertionError((task["id"], step["file"], "text does not match once"))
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
                    seen = execute(clean, task["oracle"]["code"], tools, trusted=True)
                    rows.append((task["id"], seen.get("answer") == task["expected"], seen))
                    continue
                before = grade_edit(execute(clean, task["test"]["code"], tools, trusted=True))
                # A mutant is a tempting wrong solution that the checks must catch.
                grades = []
                for steps in (task["reference"], *([m] for m in task.get("mutant", []))):
                    work = Path(tmp) / f"{project}-edited"
                    copy_tree(clean, work)
                    apply(work, task, steps)
                    grades.append(grade_edit(execute(work, task["test"]["code"], tools, trusted=True)))
                    shutil.rmtree(work)
                after, *mutants = grades
                ok = after[0] == "pass" and all(g[0] != "pass" for g in (before, *mutants))
                rows.append((task["id"], ok, [before, *grades]))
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
