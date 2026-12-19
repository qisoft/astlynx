"""Closed-loop verified benchmark. See docs/agent-benchmark.md for protocol."""

import argparse
import http.client
import json
import math
import os
import random
import re
import subprocess
import tempfile
import time
from collections import Counter, defaultdict
from contextlib import contextmanager, nullcontext
from functools import partial
from itertools import product
from pathlib import Path

import benchmark_actions as actions
import benchmark_providers as api
from benchmark_actions import valid_answer
from benchmark_session import session
from benchmark_tools import REGIMES, Tools

# Keep the public driver's low-level parser available as bench.decode_action.
decode_action = actions.decode_action
PROTOCOL = 5
TSCONFIG = '{"include":["*.ts"],"typeAcquisition":{"enable":false}}'

TASKS = {
    "locate": "Return the function declaration.",
    "references": "Return all direct call sites, including aliases. Exclude imports.",
    "impact": "Return direct and transitive call sites. Exclude imports.",
    "rename": "Rename the exported function and its uses to persistOrder. Keep local "
    "aliases, comments, strings and all other bytes unchanged.",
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


def files_match(root, name, task):
    expected = fixture(name)
    if task == "rename":
        for path in ("orders.ts", "checkout.ts", "retry.ts"):
            expected[path] = expected[path].replace(name, "persistOrder")
        expected["tsconfig.json"] = TSCONFIG
        if {path.name for path in root.iterdir()} != expected.keys():
            return False
    return all((root / path).read_bytes() == text.encode() for path, text in expected.items())


def verify(root, name, task, answer):
    if not valid_answer(answer):
        return False
    return (task == "rename" or sorted(answer) == sorted(SITES[task])) and files_match(
        root, name, task
    )


def prompt(tools, *, cli=False):
    if tools.rename_mode == "native":
        return f"""Rename the exported order storage function {tools.name} in orders.ts and its uses
to persistOrder. Preserve aliases, comments, strings, the theme function and all other bytes.
{actions.guidance("native", True) if cli else "Reply with exactly one JSON array per turn, no prose or fences."}
Start with ["preview","{tools.name}","orders.ts"]. No search or coordinates needed.
Review all sites, residuals and warnings. Only if approved, send ["apply"].
Apply verifies the approved edits and ends the attempt. No manual edits or done action.
Optional checks: ["read",file] or [operation,name] for {", ".join(tools.allowed)}.
Files: {", ".join(sorted(tools.sources))}. Do not execute code."""
    edits = (
        '["edit",file,line,old,new] replaces one whole identifier on one line for rename tasks only. '
        'Example: ["edit","example.ts",7,"oldName","persistOrder"].'
    )
    return f"""Work in this TypeScript project. Files: {", ".join(sorted(tools.sources))}.
Target the order storage function {tools.name}. Exclude the theme function.
{TASKS[tools.task]} Ignore comments, strings and unrelated names.
{actions.guidance(tools.rename_mode, cli)}
Example read: ["read","example.ts"]. Use real project paths and integer positions.
["read",file] reads a numbered file. {edits} Positions are 1-based.
Finish a lookup with the complete list of unique sites.
Do not execute code.
Allowed navigation: {", ".join(tools.allowed)}.
{("First action required before read, edit or done: " + " or ".join(tools.first)) if tools.first else ""}
["rg",name] searches literal text. ["find_symbol",name] searches LSP symbols
(raw URI ranges are zero-based). ["find_references",file,line,column] and
["go_to_definition",file,line,column] query LSP. Astlynx accepts
["definitions",name], ["references",name], ["callers",name], ["impact",name].
["route"] requests Astlynx guidance for the target and task once, as first search.
Only use actions in the allowed set plus read, the described rename actions and done. Use identifiers as names."""


def replay(tools):
    """Known-good decisions for plumbing checks. Never infer answers from search."""
    if tools.rename_mode == "native":
        yield ["preview", tools.name, "orders.ts"]
        yield ["apply"]
        return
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


def measure(text):
    size = len(text.encode("utf-8"))
    return size, (size + 3) // 4


def play(tools, args, row, *, task_prompt=None, verifier=verify, auto_check=None):
    cli = args.transport == "cli"
    text = (
        f"{task_prompt}\n{actions.guidance(tools.rename_mode, cli)}"
        if task_prompt
        else prompt(tools, cli=cli)
    )
    row["prompt_bytes"], row["prompt_tokens_estimate"] = measure(text)
    if args.provider != "replay" and (not args.live or not args.model):
        raise ValueError("live decisions require opt-in and model")
    row["_stage"] = "session"
    with session(args.provider, args.model, live=args.live) if cli else nullcontext() as decide:
        status = loop(tools, args, row, text, verifier, decide, auto_check)
        row["_stage"] = "session"
    return status


def loop(tools, args, row, text, verifier, decide, auto_check):
    # Public drivers own their submission protocol and independent verifier.
    native = tools.task == "rename" and tools.rename_mode == "native" and "repo" not in row
    messages = []
    history_estimate = 0
    script = replay(tools) if args.provider == "replay" else None
    for turn in range(1, args.turns + 1):
        if script is not None:
            action = next(script)
        else:
            # Even a failed request may have incurred unknown usage.
            row["_stage"] = "provider"
            record = api.usage(args.provider, {})
            history_estimate += measure(text)[1]
            record["visible_input_tokens_estimate"] = history_estimate
            row["requests"].append(record)
            if decide:
                raw = decide(text, record, args.rates)
            else:
                messages.append({"role": "user", "content": text})
                response = api.request(args.provider, args.model, messages)
                record.update(
                    api.usage(args.provider, response, args.rates),
                    model=response.get("model"),
                    reported_usage=response.get("usage"),
                )
                raw = api.decision(args.provider, response)
                messages.append({"role": "assistant", "content": raw})
            if not isinstance(raw, str):
                raise ValueError("invalid decision")
            history_estimate += measure(raw)[1]
            action = actions.parse_turn(raw, row, getattr(args, "malformed_dir", None))
            if action is None:
                issue = row["action_errors"][-1]
                if (
                    issue["cause"] == "unmarked_approval"
                    and getattr(tools, "can_clarify_approval", False)
                    and turn < args.turns
                    and not row["approval_clarifications"]
                ):
                    row["approval_clarifications"] += 1
                    text = (
                        "No action taken. An unmarked apply in prose is ambiguous. "
                        'To stop without writing, send ["done",[]]. '
                        "Only if you approve the current preview, send ACTION: apply. "
                        "You may also continue investigating."
                    )
                    continue
                if turn == args.turns or row["corrections"] >= row["action_corrections"]:
                    row.update(error_stage=issue["stage"], error=issue["cause"])
                    return "invalid_response" if issue["stage"] == "decode" else "invalid_action"
                row["corrections"] += 1
                text = (
                    f"Rejected response ({issue['cause']}). No action was executed this turn. "
                    "Send one corrected action using the specified argument types. "
                    + actions.guidance(tools.rename_mode, args.transport == "cli")
                )
                continue
        op, *params = action
        if op == "done":
            if native:
                row.update(error_stage="policy", error="expected_native_apply")
                return "invalid_action"
            if tools.first:
                row.update(error_stage="policy", error="mandatory_first_search")
                return "invalid_action"
            row["_stage"] = "verify"
            row["answer"] = params[0]
            if row["rename_mode"] == "manual":
                row["manual_completion"] = "explicit"
            row["rename_report_mismatch"] = tools.task == "rename" and params[0] != []
            answer = params[0]
            correct = valid_answer(answer) and verifier(tools.root, tools.name, tools.task, answer)
            return "pass" if correct else "wrong"
        row["_stage"] = "tool"
        # A failed tool may already have applied an edit. Never replay it or
        # publish its untrusted arguments in the attempt trace.
        row["calls"].append(["<failed>"])
        result = tools.invoke(op, *params)
        row["calls"][-1] = action
        if op == "read":
            row["reads"] += 1
        text = result or "(empty result)"
        size, estimate = measure(text)
        row["tool_outputs"].append({"bytes": size, "tokens_estimate": estimate})
        row["tool_output_bytes"] += size
        row["tool_output_tokens_estimate"] += estimate
        if "repo" in row and tools.rename_mode == "hybrid" and op == "apply":
            # Approval is a submission. The independent final byte check still runs.
            row["_stage"] = "verify"
            accepted = tools.verified and verifier(tools.root, tools.name, tools.task, action)
            return "pass" if accepted else "wrong"
        if native and op == "apply":
            report = json.loads(result)
            check = report.get("verification") if isinstance(report, dict) else None
            if not (
                isinstance(check, dict)
                and report.get("outcome") == "verified"
                and check.get("matches_plan") is True
                and check.get("failed") == []
                and isinstance(report.get("changed"), list)
                and report["changed"]
                and all(isinstance(path, str) and path for path in report["changed"])
            ):
                raise RuntimeError("unverified native apply")
            row["apply_verified"] = True
            # evaluate still requires the independent byte oracle for every pass.
            return "pass"
        if op == "edit" and auto_check is not None and not tools.first:
            row["_stage"] = "exact"
            if auto_check() is True:
                # No synthetic submission or provider turn. Recheck after session exit.
                row["manual_completion"] = "auto"
                return "pass"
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
        (root / "tsconfig.json").write_text(TSCONFIG)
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
                if row.get("manual_completion") and row.get("status") == "pass":
                    row.update(status="infrastructure_error", strict=False, error_stage="cleanup")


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
        if args.rename_mode == "native":
            tools.task = "rename"
            tools.rename_mode = "native"
            tools.invoke("preview", tools.name, "orders.ts")
        if "route" in allowed:
            for task in args.task:
                tools.task = task
                if not json.loads(tools.ast("route", tools.name)):
                    raise ValueError("empty route response")


def attempt(args, regime, task, naming, start, context, trial):
    name = NAMES[naming]
    row = {}
    with project(args.binary, regime, task, name, context, row) as tools:
        tools.rename_mode = args.rename_mode
        row.update(evaluate(tools, args, trial, start, naming=naming))
    return row


def public_attempt(
    tools,
    args,
    *,
    public_repo,
    commit,
    case_id,
    trial,
    start,
    task_prompt,
    verifier,
    exact=None,
    allow_auto_complete=False,
):
    """Run a caller-selected public case. Caller owns the tool boundary and cleanup."""
    if not (
        re.fullmatch(r"[\w.-]+/[\w.-]+", public_repo)
        and re.fullmatch("[0-9a-f]{40}", commit)
        and case_id
        and task_prompt
        and callable(verifier)
        and start in ("warm", "cold")
        and trial > 0
    ):
        raise ValueError("select a pinned public repository, case and trial")
    if args.provider == "replay" or not args.live or not args.model:
        raise ValueError("public attempts require an explicit live provider and model")
    if tools.task == "rename" and not callable(exact):
        raise ValueError("rename requires an independent exact check")
    return evaluate(
        tools,
        args,
        trial,
        start,
        task_prompt=task_prompt,
        verifier=verifier,
        exact=exact,
        allow_auto_complete=allow_auto_complete,
        repo=public_repo,
        commit=commit,
        case_id=case_id,
    )


def evaluate(
    tools,
    args,
    trial,
    start,
    *,
    task_prompt=None,
    verifier=verify,
    exact=None,
    allow_auto_complete=True,
    **labels,
):
    corrections = getattr(args, "action_corrections", 1)
    if corrections not in (0, 1):
        raise ValueError("action_corrections must be zero or one")
    if exact is None:
        exact = partial(files_match, tools.root, tools.name, tools.task)

    auto_complete = (
        tools.task == "rename"
        and tools.rename_mode == "manual"
        and tools.regime in ("rg", "astlynx")
        and allow_auto_complete
        and getattr(args, "auto_complete", True)
    )
    row = dict(
        labels,
        protocol=PROTOCOL,
        auto_complete=auto_complete,
        manual_completion=None,
        action_corrections=corrections,
        corrections=0,
        action_errors=[],
        extracted_turns=0,
        approval_clarifications=0,
        bom_turns=0,
        provider=args.provider,
        transport=args.transport,
        model=args.model,
        regime=tools.regime,
        task=tools.task,
        symbol=tools.name,
        start=start,
        rename_mode=tools.rename_mode if tools.task == "rename" else None,
        context=tools.context,
        trial=trial,
        calls=[],
        reads=0,
        requests=[],
        fenced_turns=0,
        rename_report_mismatch=False,
        elapsed_ms=None,
        tool_outputs=[],
        tool_output_bytes=0,
        tool_output_tokens_estimate=0,
        prompt_bytes=0,
        prompt_tokens_estimate=0,
    )
    row["_stage"] = "warmup"
    begin = None
    try:
        if start == "warm":
            tools.warm()
        row["_stage"] = "prompt"
        begin = time.perf_counter()
        row["status"] = play(
            tools,
            args,
            row,
            task_prompt=task_prompt,
            verifier=verifier,
            auto_check=exact if auto_complete else None,
        )
    except api.ProviderResponseError as error:
        row.update(status="invalid_response", error_stage=row["_stage"], error=str(error))
    except (ValueError, KeyError, TypeError, IndexError) as error:
        row["status"] = "infrastructure_error" if row["_stage"] == "exact" else "invalid_response"
        row.update(error_stage=row["_stage"], error=type(error).__name__)
    except (RuntimeError, OSError, subprocess.SubprocessError, http.client.HTTPException) as error:
        row["status"] = "infrastructure_error"
        row.update(error_stage=row["_stage"], error=type(error).__name__)
    del row["_stage"]
    if tools.task == "rename":
        try:
            row["files_exact"] = exact()
        except (
            OSError, RuntimeError, ValueError, KeyError, TypeError, IndexError,
            subprocess.SubprocessError, http.client.HTTPException,
        ) as error:
            row.update(
                files_exact=None,
                status="infrastructure_error",
                error_stage="exact",
                error=type(error).__name__,
            )
        if row["status"] == "pass" and row["files_exact"] is not True:
            row["status"] = "wrong"
    row["strict"] = strict_pass(row)
    if begin is not None:
        row["elapsed_ms"] = round((time.perf_counter() - begin) * 1000, 3)
    usage = totals(row["requests"])
    if args.provider != "replay" and not row["requests"]:
        usage = dict.fromkeys(api.METRICS, 0)
    visible = api.complete_sum([r["visible_input_tokens_estimate"] for r in row["requests"]])
    return dict(
        row,
        overhead_tokens_estimate=(
            usage["input_tokens"] - visible
            if usage["input_tokens"] is not None and visible is not None
            else None
        ),
        **usage,
        tool_calls=len(row["calls"]),
        model_calls=len(row["requests"]),
    )


def strict_pass(row):
    return (
        row["status"] == "pass"
        and row["manual_completion"] != "auto"
        and not row["action_errors"]
        and not row["bom_turns"]
        and not row["fenced_turns"]
        and not row["extracted_turns"]
        and not row["rename_report_mismatch"]
    )


def summarize(rows):
    passed = [r for r in rows if r["status"] == "pass"]
    successes = len(passed)
    all_usage = totals(rows)
    successful_usage = totals(passed)
    counts = {
        key: api.complete_sum([r[key] for r in rows])
        for key in (
            "reads",
            "tool_calls",
            "model_calls",
            "elapsed_ms",
            "tool_output_bytes",
            "tool_output_tokens_estimate",
            "overhead_tokens_estimate",
            "prompt_bytes",
            "prompt_tokens_estimate",
        )
    }
    return dict(
        attempts=len(rows),
        successes=successes,
        statuses=dict(Counter(r["status"] for r in rows)),
        pass_at_1=successes / len(rows),
        strict_pass_at_1=sum(r["strict"] for r in passed) / len(rows),
        corrections=sum(r["corrections"] for r in rows),
        malformed_turns=sum(len(r["action_errors"]) for r in rows),
        bom_turns=sum(r["bom_turns"] for r in rows),
        fenced_turns=sum(r["fenced_turns"] for r in rows),
        extracted_turns=sum(r["extracted_turns"] for r in rows),
        approval_clarifications=sum(r.get("approval_clarifications", 0) for r in rows),
        rename_report_mismatches=sum(r["rename_report_mismatch"] for r in rows),
        exact_renames=sum(r.get("files_exact") is True for r in rows),
        auto_completions=sum(r.get("manual_completion") == "auto" for r in rows),
        explicit_completions=sum(r.get("manual_completion") == "explicit" for r in rows),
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
        per_success_including_failures={
            key: value / successes if successes and value is not None else None
            for key, value in {**all_usage, **counts}.items()
        },
        **counts,
    )


def add_completion_option(parser):
    parser.add_argument(
        "--no-auto-complete",
        dest="auto_complete",
        action="store_false",
        help="require an explicit done action for manual renames (legacy scoring)",
    )


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--provider", choices=["replay", *api.KEYS], default="replay")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--model")
    parser.add_argument("--transport", choices=["api", "cli"], default="api")
    parser.add_argument("--rename-mode", choices=["manual", "native"], default="manual")
    add_completion_option(parser)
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
    parser.add_argument(
        "--action-corrections",
        type=int,
        choices=(0, 1),
        default=1,
        help="correct at most one malformed response within the turn budget",
    )
    parser.add_argument(
        "--malformed-dir", help="private local diagnostics for public fixtures only"
    )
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
    if args.rename_mode == "native" and (args.task != ["rename"] or args.regime != ["astlynx"]):
        parser.error("native rename requires --task rename --regime astlynx")
    if args.provider != "replay":
        if not args.live or not args.model:
            parser.error("live runs require --live and --model")
        if args.transport == "api" and not os.getenv(api.KEYS[args.provider]):
            parser.error("API transport requires the provider key in the environment")
    elif args.live or args.model or args.rates or args.transport == "cli":
        parser.error("replay does not accept live options")
    else:
        args.transport = "replay"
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
    config = dict(vars(args), malformed_dir=bool(args.malformed_dir))
    print(json.dumps(dict(type="config", protocol=PROTOCOL, **config)), flush=True)
    for job in jobs:
        row = attempt(args, *job)
        groups[row["regime"], row["task"], row["naming"], row["start"], row["context"]].append(row)
        print(json.dumps(dict(type="attempt", **row)), flush=True)
    for (regime, task, naming, start, context), rows in groups.items():
        print(
            json.dumps(
                dict(
                    type="summary",
                    task=task,
                    rename_mode=rows[0]["rename_mode"],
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
