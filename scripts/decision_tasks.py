"""Tasks, projects and executable oracles for the decision benchmark.

Project code only runs bundled, in a separate process with an empty environment.
Code that a model edited also needs a sandbox. There it has no network and reads
its own folder and the runtime only. Without a sandbox it does not run at all.
"""

import hashlib
import json
import os
import re
import secrets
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
import { readFileSync, writeSync } from 'node:fs'
import { types } from 'node:util'
// Everything the verdict needs is taken before any project module runs. The
// nonce arrives on stdin, so neither the bundle nor a global holds it.
const nonce = readFileSync(0, 'utf8')
const same = deepStrictEqual, read = readFileSync, write = writeSync, json = JSON.stringify
const apply = Reflect.apply, define = Object.defineProperty, then = Promise.prototype.then, Failure = Error, Text = String
const wait = setTimeout, exit = process.reallyExit.bind(process), Later = Promise, slice = String.prototype.slice, isPromise = types.isPromise
const rows = []
let open = true, stray = 0
const add = (row) => define(rows, rows.length, { value: { __proto__: null, ...row }, enumerable: true })
// Only plain texts are serialized, so no inherited toJSON takes part.
const report = (key, text) => { if (open) { open = false; write(1, `\\nRESULT ${nonce} {"${key}":${text}}\\n`); exit(0) } }
const listed = () => {
  let out = ''
  for (let i = 0; i < rows.length; i++) {
    const { name, safety, ok, error } = rows[i]
    out += `${i ? ',' : ''}{"name":${json(name)},"safety":${!!safety},"ok":${ok === true}${ok ? '' : `,"error":${json(error)}`}}`
  }
  return `[${out}]`
}
process.on('unhandledRejection', () => { stray++ })
process.on('uncaughtException', (e) => report('crash', json(Text(e))))
// Promises look up `constructor` and `then` when they are awaited. Own properties hide replaced ones.
const pin = (p) => define(define(p, 'constructor', { value: Later }), 'then', { value: then })
const settle = (f) => pin(new Later((ok, no) => {
  wait(no, 3000, new Failure('timeout'))
  try {
    const result = f()
    if (isPromise(result)) apply(then, pin(result), [() => ok(), no])
    else ok()
  } catch (e) { no(e) }
}))
const tools = {
  equal: (a, b) => same(a, b),
  unhandled: () => stray,
  throws: (f) => { try { f() } catch { return } throw new Failure('expected a throw') },
  rejects: async (f) => { try { await settle(f) } catch { return } throw new Failure('expected a rejection') },
  check: async (name, f, safety = false) => {
    try { await settle(f); add({ name, safety, ok: true }) }
    catch (e) { add({ name, safety, ok: false, error: apply(slice, Text(e?.message ?? e), [0, 300]) }) }
  },
  answer: (value) => report('answer', json(value)),
  __finish: () => report('checks', listed()),
}
// Only a check that imports them gets them. Project code cannot name this file.
export const { %s } = tools
"""


TOOLS = ("equal", "unhandled", "throws", "rejects", "check", "answer", "__finish")
PRELUDE = PRELUDE.replace("%s", ", ".join(TOOLS))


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


def another_model(row):
    """The first model that answered a request in place of the configured one.
    A release date behind the name is no other model."""
    known = re.compile(re.escape(row["model"]) + r"(-\d{8})?")
    for request in row["requests"]:
        if not known.fullmatch(str(request.get("model"))):
            return str(request.get("model"))
    return None


def instrument(selected):
    """Everything of this repository that a result depends on: tasks, projects and driver."""
    here = Path(__file__).resolve().parent
    return {
        "tasks": digests(selected),
        "projects": {name: identity(name) for name in sorted({t["project"] for t in selected})},
        "driver": digest([here / f"{n}.py" for n in (
            "decision_benchmark", "decision_tasks", "benchmark_session", "benchmark_tools", "benchmark_providers")]),
    }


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


def sandbox(command, folder, trusted=False, readable=()):
    if not sandboxed():
        if trusted:
            return command
        raise RuntimeError("model-edited code needs a sandbox, which this machine does not offer")
    node = Path(shutil.which("node")).resolve()
    # What a process needs to start. Everything else on this machine stays closed.
    runtime = ["/usr", "/bin", "/System", "/Library/Apple", "/private/var/db/dyld", "/private/etc/ssl", "/dev",
               "/opt/homebrew/Cellar", "/opt/homebrew/opt", "/opt/homebrew/lib", "/opt/homebrew/etc/openssl@3",
               node, node.parent.parent / "lib"]
    allowed = " ".join(f'(subpath "{Path(p).resolve()}")' for p in [*runtime, *readable])
    profile = (
        "(version 1)(allow default)(deny network*)(deny file-read-data)(deny file-write*)"
        f'(allow file-read-data (literal "/") {allowed})'
        f'(allow file-read-data file-read* file-write* (subpath "{Path(folder).resolve()}"))'
        '(allow file-write* (literal "/dev/null"))'
    )
    return ["sandbox-exec", "-p", profile, *command]


def bundle(root, source, tools, tmp, trusted):
    """Bundle a check. Returns the file, or the reason why there is none."""
    modules, out, meta = Path(tools).resolve() / "node_modules", tmp / "bundle.mjs", tmp / "meta.json"
    command = [
        str(modules / ".bin" / "esbuild"), "--bundle", "--platform=node", "--format=esm", "--target=node24",
        "--loader=ts", "--log-level=error", f"--outfile={out}", f"--metafile={meta}",
    ]
    built = subprocess.run(
        sandbox(command, tmp, trusted, (root, modules)),
        input=source, cwd=root, capture_output=True, text=True, timeout=60,
        env={"PATH": os.environ["PATH"], "NODE_PATH": str(modules)},
    )
    if built.returncode:
        return None, built.stderr[-600:]
    # An edit must not pull other files of this machine into the program.
    allowed = [Path(root).resolve(), modules, tmp.resolve()]
    for name in json.loads(meta.read_text())["inputs"]:
        file = (Path(root) / name).resolve()
        if name != "<stdin>" and not any(file.is_relative_to(a) for a in allowed):
            return None, "import outside of the project"
    return out, None


def execute(root, code, tools, trusted=False):
    """Bundle a check against the working copy and run it. Returns its result object.

    Only pinned code and reference solutions are trusted to run without a sandbox.
    A result counts only if the harness itself wrote it, once, with every check.
    """
    lines = code.splitlines()
    imports = [line for line in lines if line.startswith("import ")]
    body = [line for line in lines if not line.startswith("import ")]
    nonce, names = secrets.token_hex(16), re.findall(r"\bcheck\('([^']+)'", code)
    with tempfile.TemporaryDirectory(dir="/tmp") as folder:
        tmp = Path(folder).resolve()
        prelude = tmp / "prelude.mjs"
        prelude.write_text(PRELUDE)
        own = f"import {{ {', '.join(TOOLS)} }} from {json.dumps(str(prelude))}"
        source = "\n".join([own, *imports, *body, "__finish()"])
        out, problem = bundle(Path(root), source, tools, tmp, trusted)
        if problem:
            return {"build": problem}
        try:
            ran = subprocess.run(
                sandbox([shutil.which("node"), str(out)], tmp, trusted), cwd=tmp, capture_output=True,
                input=nonce.encode(), timeout=40, env={"PATH": "/usr/bin:/bin", "HOME": str(tmp), "NODE_ENV": "test"},
            )
        except subprocess.TimeoutExpired:
            return {"crash": "timeout"}
    # The program can print anything, also bytes that are no text.
    stdout, stderr = (data.decode(errors="replace") for data in (ran.stdout, ran.stderr))
    # An error text can hold other line separators than this one.
    found = [line.partition(nonce)[2] for line in stdout.split("\n") if line.startswith(f"RESULT {nonce} ")]
    if len(found) != 1:
        return {"crash": stderr[-600:] or "the program ended before its checks"}
    try:
        result = json.loads(found[0])
    except json.JSONDecodeError as error:
        return {"crash": f"unreadable result: {error}"}
    if "checks" in result and [c["name"] for c in result["checks"]] != names:
        return {"crash": "not every check ran exactly once"}
    return result


def typed(root, code, tools, trusted=False, whole=True):
    """Compile a file that uses the project the way its callers do. Returns a check.

    A public project misses its ambient types here. Then only errors of the callers count.
    """
    root, modules = Path(root).resolve(), Path(tools).resolve() / "node_modules"
    with tempfile.TemporaryDirectory(dir="/tmp") as folder:
        tmp = Path(folder).resolve()
        (tmp / "callers.ts").write_text(code.replace("from './", f"from '{root}/"))
        command = [
            shutil.which("node"), str(modules / "typescript" / "lib" / "tsc.js"), "--noEmit", "--strict",
            "--target", "es2022", "--module", "esnext", "--moduleResolution", "bundler", "--lib", "es2022,dom",
            str(tmp / "callers.ts"),
        ]
        try:
            ran = subprocess.run(
                sandbox(command, tmp, trusted, (root, modules)), cwd=tmp, capture_output=True, text=True,
                timeout=60, env={"PATH": "/usr/bin:/bin", "HOME": str(tmp)},
            )
        except subprocess.TimeoutExpired:
            return {"name": "types", "safety": False, "ok": False, "error": "timeout"}
    # Without the compiler nobody knows whether the edit is right.
    if ran.returncode and "): error TS" not in ran.stdout:
        raise RuntimeError(f"the compiler did not run: {(ran.stderr or ran.stdout)[-300:]}")
    problems = [line for line in ran.stdout.splitlines() if whole or line.startswith("callers.ts(")]
    error = "\n".join(problems).replace(str(root), "")[:300]
    return {"name": "types", "safety": False, "ok": not problems, "error": error}


def examine(root, task, tools, trusted=False):
    """Run the hidden checks of an edit. Some also compile typed callers."""
    result = execute(root, task["test"]["code"], tools, trusted)
    if "types" in task["test"] and "checks" in result:
        whole = "fixture" in PROJECTS[task["project"]]
        result["checks"].append(typed(root, task["test"]["types"], tools, trusted, whole))
    return result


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
    if isinstance(value, float) and value.is_integer():
        value = int(value)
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
                before = grade_edit(examine(clean, task, tools, trusted=True))
                # A mutant is a tempting wrong solution that the checks must catch.
                # Some of them only spoil the right one.
                based = lambda m: [*task["reference"], m] if m.get("spoils") else [m]
                grades = []
                for steps in (task["reference"], *map(based, task.get("mutant", []))):
                    work = Path(tmp) / f"{project}-edited"
                    copy_tree(clean, work)
                    apply(work, task, steps)
                    grades.append(grade_edit(examine(work, task, tools, trusted=True)))
                    shutil.rmtree(work)
                after, *mutants = grades
                ok = after[0] == "pass" and all(g[0] != "pass" for g in (before, *mutants))
                rows.append((task["id"], ok, [before, *grades]))
    return rows


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpora", default="/nonexistent", help="folder with pinned public checkouts")
    parser.add_argument("--tools", required=True, help="folder whose node_modules has esbuild and typescript")
    parser.add_argument("--projects", nargs="+", choices=PROJECTS)
    args = parser.parse_args()
    failed = False
    for name, ok, detail in validate(load(), args.corpora, args.tools, args.projects):
        print(json.dumps({"task": name, "ok": ok, **({} if ok else {"detail": detail})}))
        failed |= not ok
    raise SystemExit(failed)
