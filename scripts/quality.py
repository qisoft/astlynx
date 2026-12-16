"""Measure ranked CLI responses against a small, closed TypeScript corpus."""

import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from typing import NamedTuple

# One site per line for each name or effect kind. Keep labels independent of
# the extractor, including calls through variables and unrelated homonyms.
SOURCES = {
    "storage.ts": "export function save() { db.insert(7) }",
    "theme.ts": "export function save() { db.select(7) }",
    "theme-client.ts": "import {save} from './theme'\nfunction repaint() { save() }",
    "checkout.ts": """import {save as store} from './storage'
export function checkout() {
    store()
    bus.emit('paid')
}""",
    "retry.ts": """import {save} from './storage'
const write = save
export function retry() { write() }""",
    "web.ts": """import {checkout} from './checkout'
export function submit() { checkout() }
function dynamic(plugin: any) { plugin.run() }
function preview() { return 'save(); db.insert(7)' }""",
    "x.ts": "class A { go() {} } class B { go() {} } class C { go() { db.insert(7) } }",
    "external.ts": """import {flush} from 'vendor'
function remote() {
    flush()
    flush()
}""",
    "queue.ts": "export function flush() {}\nexport function enqueue() {}",
    "jobs.ts": "import {flush, enqueue as add} from './queue'\n"
    "function drain() { flush() }\n"
    + "\n".join(f"function job{i}() {{ add() }}" for i in range(11)),
}


class Query(NamedTuple):
    command: str
    expected: tuple = ()
    negatives: tuple = ()


TASKS = {
    "change storage.save": [
        Query(
            "definitions save --from storage.ts",
            ("storage.ts:1:save",),
            ("theme.ts:1:save",),
        ),
        Query(
            "callers save",
            ("checkout.ts:3:save", "retry.ts:3:save"),
            ("theme-client.ts:2:save", "web.ts:4:save"),
        ),
        Query(
            "impact save",
            ("checkout.ts:3:save", "retry.ts:3:save", "web.ts:2:checkout"),
            ("theme-client.ts:2:save",),
        ),
    ],
    "trace checkout writes": [
        Query("callees checkout", ("checkout.ts:3:save", "checkout.ts:4:emit")),
        Query(
            "effects submit",
            ("storage.ts:1:db.write", "checkout.ts:4:event"),
            ("theme.ts:1:db.read",),
        ),
        Query("effects retry", ("storage.ts:1:db.write",)),
        Query("effects preview", (), ("web.ts:4:db.write",)),
    ],
    "disambiguate save": [
        Query("effects save"),  # No unique target until we specify the file.
        Query(
            "effects save --from theme.ts",
            ("theme.ts:1:db.read",),
            ("storage.ts:1:db.write",),
        ),
    ],
    "check dynamic dispatch": [Query("effects dynamic")],
    "inspect go": [Query("callees go --limit 1", ("x.ts:1:insert",))],
    "audit queue users": [
        Query(
            "callers flush --limit 1",
            ("jobs.ts:2:flush",),
            ("external.ts:3:flush", "external.ts:4:flush"),
        ),
        Query("callers enqueue", tuple(f"jobs.ts:{i}:enqueue" for i in range(3, 14))),
    ],
}


def site(row, name):
    return f"{row['path']}:{row['line']}:{name}"


def score(query, response):
    expected = set(query.expected)
    negatives = set(query.negatives)
    if expected & negatives or len(expected) != len(query.expected):
        raise ValueError(f"invalid labels for {query.command}")
    if query.command.startswith("effects "):
        events = response["effects"]
        ranked = [
            None if e["evidence"] == "unknown" else site(e["chain"][-1], e["kind"])
            for e in events
        ]
    else:
        events = []
        ranked = [site(row, row["name"]) for row in response["items"]]
    hits = set(ranked) - {None}
    return {
        "command": query.command,
        "ranked": ranked,
        "truncated": response["truncated"],
        "tp": len(hits & expected),
        "tp10": len(set(ranked[:10]) & expected),
        "fp": len(hits - expected),
        "fn": len(expected - hits),
        "unexpected": sorted(hits - expected),
        "missing": sorted(expected - hits),
        "negative_hits": sorted(hits & negatives),
        "negatives": len(negatives),
        "unknown": ranked.count(None),
        "events": len(events),
    }


def ratio(n, d):
    return round(n / d, 4) if d else None


def summarize(rows):
    counts = {
        k: sum(row[k] for row in rows)
        for k in (
            "tp",
            "tp10",
            "fp",
            "fn",
            "unknown",
            "events",
            "negatives",
            "bytes",
            "ms",
        )
    }
    tp = counts["tp"]
    relevant = tp + counts["fn"]
    return {
        **counts,
        "ms": round(counts["ms"], 2),
        "queries": len(rows),
        "precision": ratio(tp, tp + counts["fp"]),
        "recall": ratio(tp, relevant),
        "recall@10": ratio(counts["tp10"], relevant),
        "unknown_rate": ratio(counts["unknown"], counts["events"]),
        "negative_hits": sum(len(row["negative_hits"]) for row in rows),
    }


def run(binary):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve() / "repo"
        root.mkdir()
        for path, source in SOURCES.items():
            (root / path).write_text(source + "\n", encoding="utf-8")
        env = dict(os.environ, ASTLYNX_HOME=str(root.parent / "state"))
        tasks = {}
        all_rows = []
        try:
            subprocess.check_output([binary, "index", root, "--json"], env=env)
            for task, queries in TASKS.items():
                rows = []
                for query in queries:
                    op, *args = query.command.split()
                    start = time.perf_counter()
                    data = subprocess.check_output(
                        [binary, op, root, *args, "--json"], env=env
                    )
                    ms = (time.perf_counter() - start) * 1000
                    response = json.loads(data)
                    if response.get("skipped"):
                        raise RuntimeError(response["skipped"])
                    rows.append(
                        dict(score(query, response), bytes=len(data), ms=round(ms, 2))
                    )
                tasks[task] = {"summary": summarize(rows), "results": rows}
                all_rows.extend(rows)
        finally:
            subprocess.run(
                [binary, "stop"], env=env, stdout=subprocess.DEVNULL, check=True
            )
        return {"summary": summarize(all_rows), "tasks": tasks}


if __name__ == "__main__":
    print(
        json.dumps(
            run(Path(os.getenv("BIN", "target/debug/astlynx")).resolve()), indent=2
        )
    )
