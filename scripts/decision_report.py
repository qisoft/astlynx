"""Aggregate decision benchmark journals and evaluate the release gate.

Totals include failed attempts. Providers are never pooled by absolute counters.
"""

import argparse
import json
import random
from collections import defaultdict
from pathlib import Path

GATE = {
    "relative_total": -0.20,   # combined point estimate for all tokens per success
    "interval": 0.95,
    "rg_regression": 0.10,     # new may not cost this much more than rg
    "minimum_tasks": 20,
    "minimum_trials": 3,
}
METRICS = ("total", "uncached", "source_lines", "turns", "tool_calls", "elapsed_ms")


def read(paths):
    rows, config = {}, []
    lost = []
    for path in paths:
        for line in Path(path).read_text().splitlines():
            row = json.loads(line)
            if row["type"] == "config":
                config.append(row["config"])
            elif row["status"] == "infrastructure":
                lost.append(row)
            else:
                rows[row["key"]] = row
    return list(rows.values()), lost, config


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


def effect(data, sample, metric, new, base):
    """Equal weight per provider: mean of (new per success / base per success - 1)."""
    ratios = []
    for arms in data.values():
        a = [r for t in sample for r in arms[new][t]]
        b = [r for t in sample for r in arms[base][t]]
        low = per_success(b, metric)
        ratios.append(per_success(a, metric) / low - 1 if low not in (0, float("inf")) else float("nan"))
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
            ratios.append(total[new] / total[base] - 1 if total[base] != float("inf") else float("inf"))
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
    names = sorted(set.intersection(*(
        {t for t, rows in arms[arm].items() if rows} for arms in data.values() for arm in (new, base))))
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
                sum(wins[new][k]["total_tokens"] for k in both) / sum(wins[base][k]["total_tokens"] for k in both) - 1)
    return out


def gate(data, rows):
    """Every condition from docs/decision-benchmark.md that a journal can decide."""
    held = group([r for r in rows if r["set"] == "heldout"])
    checks = {}
    main = compare(data, "new", "base")
    tasks = main["tasks"]
    enough = tasks >= GATE["minimum_tasks"] and all(
        len(arms[a][t]) >= GATE["minimum_trials"] for arms in data.values() for a in ("new", "base") for t in arms["base"])
    checks["complete paired data for at least 20 tasks and 3 trials"] = enough and len(data) == 2
    if not enough:
        return checks, main, {}
    for label, result in (("all tasks", main), ("held-out tasks", compare(held, "new", "base"))):
        checks[f"{label}: total tokens per success fall by 20% or more"] = result["total"]["change"] <= GATE["relative_total"]
        checks[f"{label}: 95% interval of the change is below zero"] = result["total"]["high"] < 0
        checks[f"{label}: the saving remains without cache reads"] = result["uncached"]["change"] < 0
        checks[f"{label}: source lines per success fall"] = result["source_lines"]["change"] < 0
        for provider in ("codex", "claude"):
            one = result[provider]
            checks[f"{label}: {provider} accuracy is not lower"] = one["pass_new"] >= one["pass_base"]
            checks[f"{label}: {provider} unsafe answers do not increase"] = one["unsafe_new"] <= one["unsafe_base"]
    if all("rg" in arms for arms in data.values()):
        checks["not materially more expensive than rg"] = compare(data, "new", "rg")["total"]["change"] <= GATE["rg_regression"]
    else:
        checks["not materially more expensive than rg"] = False
    return checks, main, compare(held, "new", "base")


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
    rows, lost, _ = read(args.journals)
    data = group(rows)
    print("\n".join(table(data)))
    print(f"\nInfrastructure failures outside the counts: {len(lost)}, "
          f"{sum(r['total_tokens'] or 0 for r in lost):,} known tokens")
    for other in args.versus:
        if not all(other in arms and args.new in arms for arms in data.values()):
            continue
        result = compare(data, args.new, other)
        print(f"\n{args.new} against {other}, {result['tasks']} tasks")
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
        checks, _, _ = gate(data, rows)
        print()
        for name, ok in checks.items():
            print(f"{'PASS' if ok else 'FAIL'} {name}")
        print("GO" if all(checks.values()) else "NO-GO")
        raise SystemExit(0 if all(checks.values()) else 1)


if __name__ == "__main__":
    main()
