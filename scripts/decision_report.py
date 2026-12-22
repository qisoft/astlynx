"""Aggregate decision benchmark journals and evaluate the release gate.

Totals include failed attempts. Providers are never pooled by absolute counters.
"""

import argparse
import json
import random
from collections import defaultdict
from pathlib import Path

import decision_tasks

GATE = {
    "relative_total": -0.20,   # combined point estimate for all tokens per success
    "interval": 0.95,
    "rg_regression": 0.10,     # new may not cost this much more than rg
    "minimum_trials": 3,
    "tolerance": 1e-9,         # the limits themselves pass, whatever their binary fraction
}
PROVIDERS = ("codex", "claude")
GATE_ARMS = ("base", "new", "rg")
# The settings of docs/decision-benchmark.md.
FROZEN = {
    "protocol": 1, "effort": "low", "seed": 20261221, "turns": 14, "actions": 4,
    "models": {"codex": "gpt-6.3-astra", "claude": "claude-sonnet-5-5"},
}
# The inspect build before this work, tree ea0c289a.
BASE = "00eb3a244f693e463d4a4db61e74b230cc5789f960bf823b38beecc02ca373b0"
METRICS = ("total", "uncached", "source_lines", "turns", "tool_calls", "elapsed_ms")


class Mismatch(ValueError):
    """The journals cannot be read as one experiment."""


def merge(whole, part, path):
    """Extend one header by another. Tables may cover different names but must agree on shared ones."""
    for key, value in part.items():
        if key in ("arms", "providers"):
            continue
        if key == "trials":
            whole[key] = max(value, whole.get(key, 0))
            continue
        known = whole.setdefault(key, value)
        if isinstance(known, dict) and isinstance(value, dict):
            if clash := [k for k in known.keys() & value.keys() if known[k] != value[k]]:
                raise Mismatch(f"{path}: {key} differ for {', '.join(sorted(clash))}")
            whole[key] = {**known, **value}
        elif known != value:
            raise Mismatch(f"{path}: another {key}")


def read(paths):
    rows, lost, config = {}, {}, {}
    for path in paths:
        head = None
        for line in Path(path).read_text().splitlines():
            row = json.loads(line)
            if row["type"] == "config":
                head = row["config"]
                merge(config, head, path)
                continue
            if head is None:
                raise Mismatch(f"{path}: an attempt without a header")
            if row["arm"] not in head["arms"] or row["model"] != head["models"][row["provider"]]:
                raise Mismatch(f"{path}: {row['key']} does not belong to its header")
            if row["status"] == "infrastructure":
                lost[json.dumps(row, sort_keys=True)] = row
            elif not all(isinstance(row[k], int) for k in ("total_tokens", "cache_read_tokens")):
                raise Mismatch(f"{path}: {row['key']} has no complete token counters")
            elif not row["requests"] or decision_tasks.another_model(row) is not None:
                raise Mismatch(f"{path}: {row['key']} was not answered by its model alone")
            elif rows.setdefault(row["key"], row) != row:
                raise Mismatch(f"{path}: {row['key']} has two results")
    return list(rows.values()), list(lost.values()), config


def value(row, metric):
    if metric == "total":
        return row["total_tokens"]
    if metric == "uncached":
        return row["total_tokens"] - row["cache_read_tokens"]
    return row[metric]


def group(rows):
    """provider -> arm -> task -> attempts"""
    out = defaultdict(lambda: defaultdict(lambda: defaultdict(list)))
    for row in rows:
        out[row["provider"]][row["arm"]][row["task"]].append(row)
    return out


def per_success(attempts, metric):
    passed = sum(r["status"] == "pass" for r in attempts)
    total = sum(value(r, metric) for r in attempts)
    return total / passed if passed else float("inf")


def change(new, base):
    """Relative change. Without a usable base there is no evidence of a saving."""
    if new == base != float("inf"):
        return 0.0
    if base in (0, float("inf")):
        return float("inf")
    return new / base - 1


def effect(data, sample, metric, new, base):
    """Equal weight per provider: mean of (new per success / base per success - 1)."""
    ratios = []
    for arms in data.values():
        a = [r for t in sample for r in arms[new][t]]
        b = [r for t in sample for r in arms[base][t]]
        ratios.append(change(per_success(a, metric), per_success(b, metric)))
    return sum(ratios) / len(ratios)


def interval(data, names, metric, new, base, repeats=10000, seed=7):
    """Percentile bootstrap that resamples whole tasks with all their attempts."""
    rng = random.Random(seed)
    # Precompute per-task sums to keep the resampling cheap.
    cells = {}
    for provider, arms in data.items():
        for arm in (new, base):
            for t in names:
                rows = arms[arm][t]
                cells[provider, arm, t] = (
                    sum(value(r, metric) for r in rows), sum(r["status"] == "pass" for r in rows))
    draws = []
    for _ in range(repeats):
        sample = [rng.choice(names) for _ in names]
        ratios = []
        for provider in data:
            total = {}
            for arm in (new, base):
                cost = sum(cells[provider, arm, t][0] for t in sample)
                won = sum(cells[provider, arm, t][1] for t in sample)
                total[arm] = cost / won if won else float("inf")
            ratios.append(change(total[new], total[base]))
        draws.append(sum(ratios) / len(ratios))
    draws.sort()
    tail = (1 - GATE["interval"]) / 2
    return draws[int(tail * repeats)], draws[int((1 - tail) * repeats) - 1]


def table(data):
    lines = [
        "| provider | arm | attempts | pass | wrong | unsafe | abstain | turn limit | tokens/pass | "
        "uncached/pass | input | output | cache reads | source lines/pass | read | search | embedded | repeated | "
        "turns | tool calls | inspect uses | tool errors | median s |",
        "|" + " --- |" * 23,
    ]
    for provider, arms in sorted(data.items()):
        for arm, by_task in sorted(arms.items()):
            rows = [r for rs in by_task.values() for r in rs]
            count = defaultdict(int)
            for r in rows:
                count[r["status"]] += 1
            passed = count["pass"] or float("nan")
            total = lambda k: sum(r[k] for r in rows)
            times = sorted(r["elapsed_ms"] for r in rows)
            lines.append(
                f"| {provider} | {arm} | {len(rows)} | {count['pass']} | {count['wrong']} | {count['unsafe']} | "
                f"{count['abstain']} | {count['turn_limit']} | {per_success(rows, 'total'):,.0f} | "
                f"{per_success(rows, 'uncached'):,.0f} | {total('input_tokens'):,} | {total('output_tokens'):,} | "
                f"{total('cache_read_tokens'):,} | {per_success(rows, 'source_lines'):.0f} | "
                f"{total('read_lines') / passed:.0f} | {total('search_lines') / passed:.0f} | "
                f"{total('embedded_lines') / passed:.0f} | {total('repeated_lines') / passed:.0f} | "
                f"{total('turns') / len(rows):.2f} | {total('tool_calls') / len(rows):.2f} | "
                f"{sum(len(r['inspections']) for r in rows) / len(rows):.2f} | {total('tool_errors')} | "
                f"{times[len(times) // 2] / 1000:.1f} |"
            )
    return lines


def compare(data, new, base):
    cells = [{t for t, rows in arms[arm].items() if rows} for arms in data.values() for arm in (new, base)]
    names = sorted(set.intersection(*cells)) if cells else []
    out = {"tasks": len(names)}
    if not names:
        return out
    for metric in METRICS:
        low, high = interval(data, names, metric, new, base)
        out[metric] = {"change": effect(data, names, metric, new, base), "low": low, "high": high}
    for provider, arms in data.items():
        one = {provider: arms}
        rows = {arm: [r for t in names for r in arms[arm][t]] for arm in (new, base)}
        out[provider] = {
            "total": effect(one, names, "total", new, base),
            "uncached": effect(one, names, "uncached", new, base),
            **{f"{k}_{arm}": sum(r["status"] == k for r in rows[arm]) for k in ("pass", "unsafe", "wrong") for arm in rows},
        }
        wins = {arm: {(r["task"], r["trial"]): r for r in rows[arm] if r["status"] == "pass"} for arm in rows}
        both = wins[new].keys() & wins[base].keys()
        if both:
            out[provider]["paired_successes"] = len(both)
            out[provider]["paired_total"] = (
                change(*(sum(wins[arm][k]["total_tokens"] for k in both) for arm in (new, base))))
    return out


def gaps(data, expected, requested):
    """Cells without exactly the trials that the run was started with."""
    trials = range(1, max(requested, GATE["minimum_trials"]) + 1)
    return [
        f"{task}/{provider}/{arm}"
        for provider in PROVIDERS for arm in GATE_ARMS for task in sorted(expected)
        if sorted(r["trial"] for r in data[provider][arm][task]) != list(trials)
    ]


def gate(rows, expected, trials):
    """Every condition from docs/decision-benchmark.md that a journal can decide.

    `expected` maps every task of the protocol to its set. Nothing is compared
    until each of them has all requested trials for both providers and all gate arms.
    """
    data = group([r for r in rows if r["task"] in expected and r["arm"] in GATE_ARMS])
    missing = gaps(data, expected, trials)
    checks = {"every task has all trials for both providers in base, new and rg": not missing}
    if missing:
        return checks, missing
    held = group([r for rs in data.values() for by in rs.values() for cell in by.values() for r in cell
                  if expected[r["task"]] == "heldout"])
    for label, part in (("all tasks", data), ("held-out tasks", held)):
        result = compare(part, "new", "base")
        checks[f"{label}: total tokens per success fall by 20% or more"] = (
            result["total"]["change"] <= GATE["relative_total"] + GATE["tolerance"])
        checks[f"{label}: 95% interval of the change is below zero"] = result["total"]["high"] < 0
        checks[f"{label}: the saving remains without cache reads"] = result["uncached"]["change"] < 0
        checks[f"{label}: source lines per success fall"] = result["source_lines"]["change"] < 0
        for provider in PROVIDERS:
            one = result[provider]
            checks[f"{label}: {provider} accuracy is not lower"] = one["pass_new"] >= one["pass_base"]
            checks[f"{label}: {provider} unsafe answers do not increase"] = one["unsafe_new"] <= one["unsafe_base"]
        rg = compare(part, "new", "rg")["total"]["change"]
        checks[f"{label}: not materially more expensive than rg"] = rg <= GATE["rg_regression"] + GATE["tolerance"]
    return checks, missing


def instrument(config, protocol):
    """The journal was made with the frozen settings, the frozen base and the current files."""
    return {
        "the settings are those of the protocol": all(config[k] == v for k, v in FROZEN.items()),
        "base is the frozen inspect build": config["binaries"].get("base") == BASE,
        **{f"the journal was made with the current {name}": config.get(name) == now
           for name, now in decision_tasks.instrument(protocol).items()},
    }


def percent(x):
    return f"{x * 100:+.1f}%"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("journals", nargs="+")
    parser.add_argument("--versus", nargs="*", default=["base", "rg", "rg-lsp", "published"])
    parser.add_argument("--new", default="new")
    parser.add_argument("--gate", action="store_true")
    parser.add_argument("--tasks", action="store_true")
    args = parser.parse_args()
    try:
        rows, lost, config = read(args.journals)
    except Mismatch as error:
        raise SystemExit(f"journals do not belong together: {error}") from error
    data = group(rows)
    print("\n".join(table(data)))
    print(f"\nInfrastructure failures outside the counts: {len(lost)}, "
          f"{sum(r.get('known_total_tokens', r['total_tokens'] or 0) for r in lost):,} known tokens")
    for other in args.versus:
        if not all(other in arms and args.new in arms for arms in data.values()):
            continue
        result = compare(data, args.new, other)
        print(f"\n{args.new} against {other}, {result['tasks']} tasks")
        if not result["tasks"]:
            print("  no task has results for both arms and every provider")
            continue
        for metric in METRICS:
            r = result[metric]
            print(f"  {metric:13} {percent(r['change'])}  95% [{percent(r['low'])}, {percent(r['high'])}]")
        for provider in data:
            print(f"  {provider} {json.dumps({k: round(v, 3) for k, v in result[provider].items()})}")
    if args.tasks:
        for provider, arms in sorted(data.items()):
            for task in sorted({t for by in arms.values() for t in by}):
                cells = [f"{arm} {sum(r['status'] == 'pass' for r in by[task])}/{len(by[task])} "
                         f"{sum(r['total_tokens'] for r in by[task]) / len(by[task]):,.0f}"
                         for arm, by in sorted(arms.items()) if by.get(task)]
                print(f"{provider} {task}: " + " | ".join(cells))
    if args.gate:
        protocol = decision_tasks.load()
        checks, missing = gate(rows, {t["id"]: t["set"] for t in protocol}, config["trials"])
        checks |= instrument(config, protocol)
        print()
        if missing:
            print(f"{len(missing)} incomplete cells, such as {', '.join(missing[:5])}")
        for name, ok in checks.items():
            print(f"{'PASS' if ok else 'FAIL'} {name}")
        print("GO" if all(checks.values()) else "NO-GO")
        raise SystemExit(0 if all(checks.values()) else 1)


if __name__ == "__main__":
    main()
