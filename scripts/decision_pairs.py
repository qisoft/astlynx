"""Check the semantic counterexamples of benchmarks/decisions/pairs.toml.

Each expected fact is checked twice. First against the running code, so a label
cannot be wrong. Then against the card of the given binary, which must state the
same fact. A card that says nothing counts as silent, never as correct.
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

PAIRS = Path(__file__).resolve().parent.parent / "benchmarks/decisions/pairs.toml"

HARNESS = """
const log = [];
globalThis.bus = {emit: () => log.push(['send'])};
globalThis.db = {insert: (value) => log.push(['write', value])};
const now = Date.now, random = Math.random, push = Array.prototype.push;
Date.now = () => { log.push(['clock']); return now() };
Math.random = () => { log.push(['random']); return random() };
"""

RUN = """
const runs = [];
log.push = push;  // The log itself must not count as a target.
for (const call of CALLS) {
  log.length = 0;
  const targets = new Set();
  Array.prototype.push = function (...items) { targets.add(this); return push.apply(this, items) };
  let result, failed = false;
  try { result = call() } catch { failed = true }
  Array.prototype.push = push;
  const own = [...log];
  // A returned callback can run any number of times. Two are enough to see it.
  if (typeof result === 'function') { result(); result() }
  runs.push({result: typeof result === 'function' ? 'function' : result, failed, log: own, all: [...log],
    targets: targets.size});
}
console.log(JSON.stringify(runs));
"""


def execute(symbol, variant):
    calls = list(variant["calls"])
    between = variant.get("between")
    if between or len(calls) == 1:
        calls = [calls[0], between or "0", calls[0]]
    code = "\n".join([
        HARNESS, variant["source"],
        f"const CALLS = [{', '.join(f'() => {c}' for c in calls)}];", RUN,
    ])
    with tempfile.TemporaryDirectory() as tmp:
        file = Path(tmp) / "case.ts"
        file.write_text(code)
        out = subprocess.run(["node", "--no-warnings", str(file)], capture_output=True, text=True,
                             timeout=30, env={"PATH": os.environ["PATH"]})
    if out.returncode:
        raise RuntimeError(out.stderr)
    runs = json.loads(out.stdout)
    return [runs[0], runs[2]] if len(variant["calls"]) == 1 else runs


def bounds(runs, kind):
    counts = [sum(e[0] == kind for e in r["log"]) for r in runs if not r["failed"]] or [0]
    return [min(counts), max(counts)]


def repeats(runs, kind):
    """No limit can be observed, but some call or its callback must do it more than once."""
    return any(sum(e[0] == kind for e in r["all"]) > 1 for r in runs if not r["failed"])


def truth(variant, runs):
    """What the executed calls show for each expected fact."""
    expect, found = variant["expect"], {}
    for key, want in expect.items():
        if key == "can_differ":
            found[key] = runs[0]["result"] != runs[1]["result"]
        elif key == "clock":
            found[key] = any(e[0] == "clock" for r in runs for e in r["log"])
        elif key in ("sends", "writes"):
            low, high = bounds(runs, key[:-1])
            if want[1] == -1 and repeats(runs, key[:-1]):
                high = -1
            found[key] = [low, high]
        elif key == "same_target":
            found[key] = runs[0]["targets"] == 1
        elif key == "order":
            def shape(run):
                wrote = any(e[0] == "write" for e in run["log"])
                return (wrote, run["failed"])
            shapes = {shape(r) for r in runs}
            found[key] = ("write-error" if (True, True) in shapes
                          else "error-write" if {(False, True), (True, False)} <= shapes
                          else "error-only" if shapes == {(False, True)} else "write-only")
        elif key == "random_write":
            values = [e[1] for r in runs for e in r["log"] if e[0] == "write"]
            found[key] = len(set(values)) > 1 if values else "no write"
        elif key == "factor":
            found[key] = round(runs[0]["result"] / 100, 6)
        elif key in ("writer", "effects", "unknown"):
            found[key] = want  # about the card only
    return found


SELECT = "source,sequence,inputs,effects,mutations,determinism,uses"
OLD = "signature,effects,mutations,throws,determinism"


def inspect(binary, root, symbol, limit=None):
    for fields in (SELECT, OLD):
        out = subprocess.run(
            [binary, "inspect", str(root), symbol, "--json", "--select", fields,
             *(["--limit", str(limit)] if limit else [])],
            capture_output=True, text=True, timeout=60)
        if not out.returncode:
            return json.loads(out.stdout)
    raise RuntimeError(out.stderr)


def items(card, key):
    return (card.get(key) or {}).get("items", [])


def claims(card, limited, expect):
    """Facts a reader takes from the card. None means that it says nothing."""
    out = {}
    kinds = card.get("effect_kinds")
    short = limited.get("effect_kinds")

    def count(kind, source=kinds, rows=card):
        # Only a complete analysis says that something never happens. Pairs about
        # an unresolved call check the reported gap on their own.
        gap = rows.get("incomplete") or rows.get("unknown_count")
        complete = not gap or "unknown" in expect
        if source is not None:
            hits = [k for k in source if k["kind"] == kind]
            if not hits:
                return [0, 0] if complete else None
            high = [k["at_most"] for k in hits]
            return [sum(k["at_least"] for k in hits), -1 if None in high else sum(high)]
        # The old card lists sites. Read a condition as optional.
        if "effects" not in rows:
            return None
        hits = [e for e in items(rows, "effects") if e["kind"] == kind]
        if not hits and (rows["effects"].get("more") or not complete):
            return None
        return [sum("condition" not in e and "timing" not in e for e in hits), len(hits)]

    for key, want in expect.items():
        if key in ("sends", "writes"):
            kind = "event" if key == "sends" else "db.write"
            value = count(kind)
            if value is not None and value != count(kind, short, limited):
                value = "hidden by --limit 1"
            out[key] = value
        elif key == "clock":
            time = count("time")
            out[key] = None if time is None else time[1] != 0
        elif key == "can_differ":
            if "inputs" not in card:
                out[key] = None
                continue
            stable = {r["stable"] for r in items(card, "inputs")}
            varied = [count("time"), count("random")]
            differs = "no" in stable or any(v and v[1] for v in varied)
            out[key] = None if not differs and None in varied else differs
        elif key == "writer":
            writers = [w["owner"] for r in items(card, "inputs") for w in r.get("writers", [])]
            out[key] = want if want in writers else None
        elif key == "same_target":
            rows = [r for r in items(card, "mutations") if r["kind"] == "mutation.array"]
            names = [r.get("resource") for r in rows]
            out[key] = None if len(rows) < 2 or None in names else len(set(names)) == 1
        elif key == "order":
            if "sequence" not in card:
                out[key] = None
                continue
            steps = [r for r in items(card, "sequence") if not r.get("caught")]
            write = next((r for r in steps if r["kind"] == "db.write"), None)
            error = next((r for r in steps if r["kind"] == "error"), None)
            if not error:
                out[key] = "write-only" if write else None
            elif not write:
                out[key] = "error-only"
            elif write["step"] < error["step"]:
                left = [a["step"] for f in (card.get("after_failure") or {}).get("items", [])
                        if f["step"] == error["step"] for a in f["after"]]
                out[key] = "write-error" if write["step"] in left else None
            else:
                out[key] = "error-write"
        elif key == "random_write":
            writes = [r for r in items(card, "effects") if r["kind"] == "db.write"]
            fresh = any("random" in r.get("varies_with", []) for r in writes)
            # A write that is not listed says nothing about its input.
            gap = card.get("incomplete") or (card.get("effects") or {}).get("more")
            listed = writes and not gap
            out[key] = True if fresh else False if listed else None
        elif key == "factor":
            text = "\n".join(line for f in items(card, "source") for line in f["lines"])
            text = text or str(card.get("signature"))
            out[key] = want if f"*{want}" in text else None
        elif key == "effects":
            listed = {k["kind"] for k in short or []} | {e["kind"] for e in items(limited, "effects")}
            out[key] = want if set(want) <= listed else sorted(listed)
        elif key == "unknown":
            out[key] = card.get("unknown_count", 0) > 0
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/astlynx"))
    parser.add_argument("--allow-misses", action="store_true", help="Report an old binary without failing")
    args = parser.parse_args()
    binary = str(args.binary.resolve())
    pairs = tomllib.loads(PAIRS.read_text())["pair"]
    totals = {"correct": 0, "wrong": 0, "silent": 0}
    failed = False
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        os.environ["ASTLYNX_HOME"] = str(Path(tmp) / "home")
        os.mkdir(os.environ["ASTLYNX_HOME"], 0o700)
        try:
            for i, pair in enumerate(pairs):
                for j, variant in enumerate(pair["variant"]):
                    name = f"{pair['name']} {j + 1}"
                    expect = variant["expect"]
                    if (shown := truth(variant, execute(pair["symbol"], variant))) != expect:
                        failed = True
                        print(f"LABEL {name}: executed {shown}, expected {expect}")
                    root = Path(tmp).resolve() / f"case-{i}-{j}"
                    root.mkdir()
                    (root / "app.ts").write_text(variant["source"])
                    card = inspect(binary, root, pair["symbol"])
                    said = claims(card, inspect(binary, root, pair["symbol"], 1), expect)
                    for key, want in expect.items():
                        state = ("correct" if said[key] == want
                                 else "silent" if said[key] is None else "wrong")
                        totals[state] += 1
                        if state != "correct":
                            print(f"{state.upper()} {name}: {key} expected {want}, card says {said[key]}")
        finally:
            subprocess.run([binary, "stop"], capture_output=True)
    print(json.dumps(totals))
    if failed or (not args.allow_misses and totals["wrong"] + totals["silent"]):
        sys.exit(1)


if __name__ == "__main__":
    main()
