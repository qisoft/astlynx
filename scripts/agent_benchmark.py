"""Closed-loop verified benchmark. See docs/agent-benchmark.md for protocol."""

import argparse
import http.client
import json
import math
import os
import random
import subprocess
import tempfile
import time
from collections import Counter, defaultdict
from contextlib import contextmanager
from itertools import product
from pathlib import Path

import benchmark_providers as api
from benchmark_tools import REGIMES, Tools

TASKS = {
    "locate": "Return the function declaration.",
    "references": "Return all direct call sites, including aliases. Exclude imports.",
    "impact": "Return direct and transitive call sites. Exclude imports.",
    "rename": "Rename the exported function and its uses to persistOrder. Keep local "
    "aliases, comments, strings and all other bytes unchanged. Return [].",
}
NAMES = {"unique": "archiveOrder", "ambiguous": "save"}
SITES = {
    "locate": ["orders.ts:2"],
    "references": ["checkout.ts:3", "retry.ts:3"],
    "impact": ["checkout.ts:3", "retry.ts:3", "entry.ts:5", "entry.ts:6"],
    "rename": [],
}


def fixture(name):
    return {
        "orders.ts": f"// Store an order\nexport function {name}(id: number) {{\n"
        "  return id + 1\n}\n",
        "checkout.ts": f"import {{ {name} }} from './orders'\n"
        f"export function checkout() {{\n  return {name}(42)\n}}\n",
        "retry.ts": f"import {{ {name} as store }} from './orders'\n"
        "export function retry() {\n  return store(7)\n}\n",
        "theme.ts": "export function save() { return 'dark' }\n"
        "export function repaint() { return save() }\n",
        "entry.ts": "import { checkout } from './checkout'\nimport { retry } from './retry'\n"
        "import { repaint } from './theme'\nexport function run() {\n"
        "  checkout()\n  retry()\n  repaint()\n}\n"
        f"// {name}(42)\nexport const sample = '{name}(42)'\n",
    }


def verify(root, name, task, answer):
    expected = fixture(name)
    if task == "rename":
        for path in ("orders.ts", "checkout.ts", "retry.ts"):
            expected[path] = expected[path].replace(name, "persistOrder")
    return (
        isinstance(answer, list)
        and all(isinstance(s, str) for s in answer)
        and sorted(answer) == sorted(SITES[task])
        and all((root / path).read_bytes() == text.encode() for path, text in expected.items())
    )


def prompt(tools):
    return f"""Work in this TypeScript project. Files: {", ".join(sorted(tools.sources))}.
Target the order storage function {tools.name}. Exclude the theme function.
{TASKS[tools.task]} Ignore comments, strings and unrelated names.
Reply with exactly one JSON array per turn, no prose or fences.
["read",file] reads a numbered file. ["edit",file,line,old,new] replaces one
whole identifier on one line for rename tasks only. Positions are 1-based. ["done",["file.ts:line",...]]
finishes with the complete list of unique sites. Do not execute code.
Allowed navigation: {", ".join(tools.allowed)}.
{("First action required before read, edit or done: " + " or ".join(tools.first)) if tools.first else ""}
["rg",name] searches literal text. ["find_symbol",name] searches LSP symbols
(raw URI ranges are zero-based). ["find_references",file,line,column] and
["go_to_definition",file,line,column] query LSP. Astlynx accepts
["definitions",name], ["references",name], ["callers",name], ["impact",name].
["route"] requests Astlynx guidance for the target and task once, as first search.
Only use actions in the allowed set plus read, edit and done. Use identifiers as names."""


def replay(tools):
    """Known-good decisions for plumbing checks. Never infer answers from search."""
    if tools.regime == "adaptive":
        yield ["route"]
    op = {"rg": "rg", "agent-lsp": "find_symbol", "free": "rg"}.get(tools.regime)
    if not op:
        op = {"locate": "definitions", "impact": "impact"}.get(tools.task, "references")
    yield [op, tools.name]
    yield ["read", "orders.ts"]
    if tools.regime == "agent-lsp":
        yield ["find_references", "orders.ts", 2, 17]
    if tools.task == "rename":
        for path, line in [
            ("orders.ts", 2),
            ("checkout.ts", 1),
            ("checkout.ts", 3),
            ("retry.ts", 1),
        ]:
            yield ["edit", path, line, tools.name, "persistOrder"]
    yield ["done", SITES[tools.task]]


def play(tools, args, row):
    messages = [{"role": "user", "content": prompt(tools)}]
    script = replay(tools) if args.provider == "replay" else None
    for _ in range(args.turns):
        if script is not None:
            action = next(script)
        else:
            # Even a failed request may have incurred unknown usage.
            row["requests"].append(api.usage(args.provider, {}))
            response = api.request(args.provider, args.model, messages)
            row["requests"][-1] = dict(
                api.usage(args.provider, response, args.rates),
                model=response.get("model"),
                reported_usage=response.get("usage"),
            )
            raw = api.decision(args.provider, response)
            messages.append({"role": "assistant", "content": raw})
            action = json.loads(raw)
        if not isinstance(action, list) or not action or not isinstance(action[0], str):
            return "invalid_action"
        op, *params = action
        if op == "done":
            if tools.first or len(params) != 1:
                return "invalid_action"
            row["answer"] = params[0]
            return "pass" if verify(tools.root, tools.name, tools.task, params[0]) else "wrong"
        row["calls"].append(action)
        result = tools.invoke(op, *params)
        if op == "read":
            row["reads"] += 1
        messages.append({"role": "user", "content": result or "(empty result)"})
    return "turn_limit"


def totals(records):
    return {key: api.complete_sum([r[key] for r in records]) for key in api.METRICS}


@contextmanager
def project(binary, regime, task, name, context, row=None):
    sources = fixture(name)
    # macOS Unix sockets require a short path.
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp).resolve() / "src"
        root.mkdir()
        (root / "tsconfig.json").write_text(
            '{"include":["*.ts"],"typeAcquisition":{"enable":false}}'
        )
        for path, source in sources.items():
            (root / path).write_text(source)
        tools = Tools(root, sources, regime, task, name, context, binary)
        try:
            yield tools
        finally:
            try:
                tools.close()
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                if row is None:
                    raise
                row["cleanup_error"] = type(error).__name__


def preflight(args):
    # Older CLIs silently ignore trailing positional arguments. Verify source
    # content on a separate root before spending any provider tokens.
    allowed = set().union(*(REGIMES[r] for r in args.regime))
    if args.context != ["plain"] and any("definitions" not in REGIMES[r] for r in args.regime):
        raise ValueError("run context comparisons separately from rg and agent-lsp")
    with project(args.binary, "free", "locate", NAMES["unique"], "plain") as tools:
        if "rg" in allowed:
            tools.grep(tools.name)
        if "find_symbol" in allowed:
            tools.semantic("find_symbol", tools.name)
        if "definitions" in allowed:
            for context in args.context:
                tools.context = context
                result = tools.ast("references", tools.name)
                has_line = "return archiveOrder(42)" in result
                has_neighbor = "export function checkout()" in result
                if (has_line, has_neighbor) != (context != "plain", context == "2"):
                    raise ValueError(f"unverified context {context}, check the Astlynx build")
        if "route" in allowed:
            for task in args.task:
                tools.task = task
                if not json.loads(tools.ast("route", tools.name)):
                    raise ValueError("empty route response")


def attempt(args, regime, task, naming, start, context, trial):
    name = NAMES[naming]
    row = {
        "regime": regime,
        "task": task,
        "naming": naming,
        "start": start,
        "context": context,
        "trial": trial,
        "calls": [],
        "reads": 0,
        "requests": [],
        "elapsed_ms": None,
    }
    with project(args.binary, regime, task, name, context, row) as tools:
        begin = None
        try:
            if start == "warm":
                tools.warm()
            begin = time.perf_counter()
            row["status"] = play(tools, args, row)
        except (ValueError, KeyError, TypeError, IndexError) as error:
            row["status"] = "invalid_response"
            row["error"] = type(error).__name__
        except (
            RuntimeError,
            OSError,
            subprocess.SubprocessError,
            http.client.HTTPException,
        ) as error:
            row["status"] = "infrastructure_error"
            row["error"] = str(error) if type(error) is RuntimeError else type(error).__name__
        finally:
            if begin is not None:
                row["elapsed_ms"] = round((time.perf_counter() - begin) * 1000, 3)
    usage = totals(row["requests"])
    if args.provider != "replay" and not row["requests"]:
        usage = dict.fromkeys(api.METRICS, 0)
    return dict(
        row,
        **usage,
        tool_calls=len(row["calls"]),
        model_calls=len(row["requests"]),
    )


def summarize(rows):
    passed = [r for r in rows if r["status"] == "pass"]
    successes = len(passed)
    all_usage = totals(rows)
    successful_usage = totals(passed)
    return dict(
        attempts=len(rows),
        successes=successes,
        statuses=dict(Counter(r["status"] for r in rows)),
        pass_at_1=successes / len(rows),
        all_attempts=all_usage,
        successful_attempts=successful_usage,
        tokens_per_success=(
            successful_usage["total_tokens"] / successes
            if successful_usage["total_tokens"] is not None
            else None
        ),
        tokens_per_success_including_failures=(
            all_usage["total_tokens"] / successes
            if successes and all_usage["total_tokens"] is not None
            else None
        ),
        **{
            key: api.complete_sum([r[key] for r in rows])
            for key in ("reads", "tool_calls", "model_calls", "elapsed_ms")
        },
    )


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--provider", choices=["replay", *api.KEYS], default="replay")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--model")
    parser.add_argument(
        "--rates", nargs=4, type=float, metavar=("INPUT", "READ", "WRITE", "OUTPUT")
    )
    parser.add_argument("--binary", default="target/release/astlynx")
    parser.add_argument("--regime", nargs="+", choices=REGIMES, default=["rg"])
    parser.add_argument("--task", nargs="+", choices=TASKS, default=list(TASKS))
    parser.add_argument("--naming", nargs="+", choices=NAMES, default=list(NAMES))
    parser.add_argument("--start", nargs="+", choices=["cold", "warm"], default=["cold", "warm"])
    parser.add_argument("--context", nargs="+", choices=["plain", "0", "2"], default=["plain"])
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--turns", type=int, default=20)
    parser.add_argument("--seed", type=int, default=11)
    args = parser.parse_args(argv)
    args.binary = str(Path(args.binary).resolve())
    for values in (args.regime, args.task, args.naming, args.start, args.context):
        if len(set(values)) != len(values):
            parser.error("use --trials for repeated attempts")
    if min(args.trials, args.turns) < 1:
        parser.error("trials and turns must be positive")
    if args.rates and any(not math.isfinite(n) or n < 0 for n in args.rates):
        parser.error("rates must be finite and nonnegative")
    if args.provider != "replay":
        if not args.live or not args.model or not os.getenv(api.KEYS[args.provider]):
            parser.error(
                "live runs require --live, --model and the provider key in the environment"
            )
    elif args.live or args.model or args.rates:
        parser.error("replay does not accept live options")
    return args


def main():
    args = parse()
    try:
        preflight(args)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        raise SystemExit(f"preflight failed: {error}") from error
    jobs = list(
        product(
            args.regime, args.task, args.naming, args.start, args.context, range(1, args.trials + 1)
        )
    )
    random.Random(args.seed).shuffle(jobs)
    groups = defaultdict(list)
    print(json.dumps(dict(type="config", protocol=1, **vars(args))), flush=True)
    for job in jobs:
        row = attempt(args, *job)
        groups[row["regime"], row["naming"], row["start"], row["context"]].append(row)
        print(json.dumps(dict(type="attempt", **row)), flush=True)
    for (regime, naming, start, context), rows in groups.items():
        print(
            json.dumps(
                dict(
                    type="summary",
                    regime=regime,
                    naming=naming,
                    start=start,
                    context=context,
                    **summarize(rows),
                )
            )
        )
    if any(
        "cleanup_error" in row
        or row["status"] == "infrastructure_error"
        or (args.provider == "replay" and row["status"] != "pass")
        for rows in groups.values()
        for row in rows
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
