"""Compare navigation of two binaries on read-only checkouts. Each binary has its
own state folder. Prints one JSON object with latency, memory, disk and answers.

cases.json is a list of {"name", "file"} per checkout folder name.
"""
import argparse
import json
import os
import random
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

QUERIES = {
    "callers": lambda c: ["callers", c["name"], "--from", c["file"], "--format", "agent"],
    "callers watch": lambda c: ["callers", c["name"], "--from", c["file"], "--format", "agent", "--watch"],
    "impact": lambda c: ["impact", c["name"], "--from", c["file"], "--depth", "2", "--format", "agent"],
    "explain": lambda c: ["explain", c["name"], "--from", c["file"]],
    "inspect": lambda c: ["inspect", c["name"], "--from", c["file"]],
}


class Runner:
    def __init__(self, binary, root, home):
        self.binary, self.root, self.home = str(binary), str(root), home
        self.env = {**os.environ, "ASTLYNX_HOME": str(home)}

    def run(self, args, timeout=900):
        start = time.perf_counter()
        done = subprocess.run([self.binary, args[0], self.root, *args[1:]], env=self.env,
                              capture_output=True, text=True, timeout=timeout)
        ms = (time.perf_counter() - start) * 1000
        if done.returncode:
            raise RuntimeError((args, done.stderr[-400:]))
        return ms, done.stdout

    def memory(self):
        """Resident KiB of every process started from this binary."""
        rows = subprocess.run(["ps", "-axo", "rss=,command="], capture_output=True, text=True).stdout
        return sum(int(r.split()[0]) for r in rows.splitlines() if self.binary in r)

    def stop(self):
        subprocess.run([self.binary, "stop"], env=self.env, capture_output=True)


def cold(runner, case):
    peak, done = [0], threading.Event()

    def watch():
        while not done.wait(0.25):
            peak[0] = max(peak[0], runner.memory())

    thread = threading.Thread(target=watch)
    thread.start()
    try:
        ms, _ = runner.run(QUERIES["callers"](case))
    finally:
        done.set()
        thread.join()
    return {"cold_ms": round(ms), "peak_rss_mib": round(peak[0] / 1024)}


def sites(runner, case):
    _, text = runner.run(["callers", case["name"], "--from", case["file"], "--json", "--limit", "500"])
    found = json.loads(text)
    rows = sorted(f"{r['path']}:{r['line']}:{r['column']}" for r in found["items"])
    return {"sites": rows, "cut": bool(found.get("truncated"))}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--cases", required=True)
    parser.add_argument("--repeats", type=int, default=10)
    parser.add_argument("checkouts", nargs="+")
    args = parser.parse_args()
    cases = json.loads(Path(args.cases).read_text())
    order = random.Random(20261221)
    report = {}
    for root in map(Path, args.checkouts):
        rows = cases[root.name]
        homes = Path(tempfile.mkdtemp(prefix="astlynx-nav-"))
        # A copy per name tells the processes of equal builds apart.
        runners = {}
        for item in args.binary:
            name, path = item.split("=", 1)
            binary = homes / f"{name}-astlynx"
            shutil.copy2(path, binary)
            runners[name] = Runner(binary, root, homes / name)
        try:
            out = {name: cold(r, rows[0]) for name, r in runners.items()}
            answers = {name: [sites(r, c) for c in rows] for name, r in runners.items()}
            samples = {}
            for r in runners.values():
                r.run(QUERIES["callers watch"](rows[0]))
            jobs = [(n, q, c) for n in runners for q in QUERIES for c in rows] * args.repeats
            order.shuffle(jobs)
            for name, query, case in jobs:
                samples.setdefault((name, query), []).append(runners[name].run(QUERIES[query](case))[0])
            for (name, query), values in sorted(samples.items()):
                cuts = statistics.quantiles(values, n=20)
                out[name][query] = {"p50": round(cuts[9], 1), "p95": round(cuts[18], 1), "n": len(values)}
            for name, r in runners.items():
                out[name]["warm_rss_mib"] = round(r.memory() / 1024)
                r.stop()
                size = sum(f.stat().st_size for f in r.home.rglob("*") if f.is_file())
                out[name]["disk_mib"] = round(size / 2**20)
            first = next(iter(answers.values()))
            same = all(a == first for a in answers.values())
            # Equal parts of two longer lists prove nothing.
            cut = any(c["cut"] for a in answers.values() for c in a)
            out["same_callers"] = "inconclusive" if same and cut else same
            out["caller_sites"] = {n: sum(len(c["sites"]) for c in a) for n, a in answers.items()}
            report[root.name] = out
        finally:
            for r in runners.values():
                r.stop()
            shutil.rmtree(homes, ignore_errors=True)
    print(json.dumps(report, indent=1))


if __name__ == "__main__":
    main()
