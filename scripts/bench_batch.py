"""Measure warm CLI round trips and delayed visibility on an isolated fixture."""

import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from time import perf_counter

BIN = Path(os.getenv("BIN", "target/release/astlynx")).resolve()
FILES = int(os.getenv("FILES", "3000"))
ROUNDS = int(os.getenv("ROUNDS", "9"))
QUERIES = [
    {"op": op, "name": "target"}
    for op in ("definitions", "references", "callers", "callees", "impact")
]


def run(root, env):
    def call(op, *args):
        return json.loads(subprocess.check_output([BIN, op, root, *args, "--json"], env=env))

    def batch(*flags):
        return call("batch", json.dumps(QUERIES), *flags)

    def measure(label, request):
        samples = []
        hits = 0
        for _ in range(ROUNDS):
            start = perf_counter()
            reply = request()
            samples.append((perf_counter() - start) * 1000)
            if isinstance(reply, dict):
                hits += reply["refresh"] == "watch-hit"
                reply = [item["result"] for item in reply["results"]]
            assert reply == expected
        print(label, "median ms", round(median(samples), 2), "watch hits", hits)

    def separate():
        return [call(q["op"], q["name"]) for q in QUERIES]

    def freshness(*flags):
        file = root / "probe.ts"
        for action in ["create", "edit", "replace", "delete"]:
            if action == "delete":
                file.unlink()
            elif action == "replace":
                temp = root / "saving"
                temp.write_text("function replacement() {}")
                temp.replace(file)
            else:
                file.write_text(f"function {action}() {{}}")
            start = perf_counter()
            stale = 0
            name = {"delete": "replacement", "replace": "replacement"}.get(action, action)
            while True:
                result = call("definitions", name, *flags)
                if bool(result["items"]) == (action != "delete"):
                    break
                assert flags and perf_counter() - start < 7, (action, result)
                stale += 1
            ms = (perf_counter() - start) * 1000
            print(flags or "default", action, "visible ms", round(ms, 2), "stale", stale)
        assert call("definitions", "target", "--watch")["generation"] == call("verify")["generation"]

    for i in range(FILES):
        (root / f"{i}.ts").write_text(f"export function f{i}() {{}}")
    (root / "main.ts").write_text("function target() { f0() }\nfunction caller() { target() }")
    call("index")
    expected = separate()
    measure("separate", separate)
    measure("batch", batch)
    batch("--watch")
    measure("watched batch", lambda: batch("--watch"))
    freshness()
    batch("--watch")
    freshness("--watch")


with tempfile.TemporaryDirectory() as tmp:
    project = Path(tmp).resolve() / "repo"
    project.mkdir()
    environment = dict(os.environ, ASTLYNX_HOME=str(project.parent / "state"))
    try:
        run(project, environment)
    finally:
        subprocess.run([BIN, "stop"], env=environment, check=True)
