"""Pinned OSS smoke checks in disposable Git clones. Run after cargo build --release."""

import concurrent.futures as cf
import json
import os
import statistics as st
import subprocess as sp
import tempfile
import time
from pathlib import Path

a = Path(os.environ.get("BIN", "target/release/astlynx")).resolve()
repos = {
    "tokio-rs/tokio": "c0187b1b035d88c25f42d1fc3e60011791ad8196",
    "django/django": "3744cfd4f41dbab5ff5f96ebe5f94478c42031eb",
    "webpack/webpack": "a84b5db7c9d6dd6db768280d993f83e373f00d40",
    "dotnet/aspnetcore": "048b60aee22ff151519b963270eaded2021f5e4f",
    "microsoft/vscode": "2de9b7417d5825cfcea72f5da649d77d413fc261",
}
d: Path
cases = {
    "tokio": (
        "poll_tick",
        "tokio/src/time/interval.rs",
        461,
        "tokio/src/time/interval.rs",
        444,
        "rs",
        "pub fn astlynx_probe() { let _ = Instant::now(); }",
        "time",
        477,
    ),
    "django": (
        "get_random_string",
        "django/utils/crypto.py",
        67,
        "django/middleware/csrf.py",
        56,
        "py",
        "def astlynx_probe(): return time.time()",
        "random",
        78,
    ),
    "webpack": (
        "applyOutputDefaults",
        "lib/config/defaults.js",
        1637,
        "lib/config/defaults.js",
        436,
        "js",
        "function astlynx_probe(){Date.now()}",
        "fs.read",
        1696,
    ),
    "aspnetcore": (
        "ResolveFileBasedApp",
        "src/Tools/Shared/SecretsHelpers/ProjectIdResolver.cs",
        114,
        "src/Tools/Shared/SecretsHelpers/ProjectIdResolver.cs",
        53,
        "cs",
        'class AstlynxFixture { public void astlynx_probe(){ File.ReadAllText("x"); } }',
        "fs.read",
        162,
    ),
    "vscode": (
        "randomChance",
        "src/vs/base/common/numbers.ts",
        118,
        "src/vs/workbench/services/search/common/searchService.ts",
        357,
        "ts",
        "function astlynx_probe(){Date.now()}",
        "random",
        120,
    ),
}


def query(r, op, name="", *args):
    t = time.monotonic()
    data = sp.check_output([a, op, d / r, name, *args, "--json"], timeout=600)
    return json.loads(data), round(1000 * (time.monotonic() - t)), len(data)


def probe(r):
    name, path, line, caller, cl, ext, body, kind, site = cases[r]

    def hit(v, p, n):
        return any(i["path"] == p and i["line"] == n for i in v["items"])

    times = []
    for _ in range(5):
        result, t, b = query(r, "definitions", name)
        times.append(t)
    z = {
        "name": name,
        "definition": hit(result, path, line),
        "count": len(result["items"]),
        "ms": times,
        "median": st.median(times),
        "bytes": b,
    }
    for op in ("references", "callers", "impact", "effects", "diagnostics"):
        args = ["--from", path] if op == "effects" and z["count"] > 1 else []
        v, t, b = query(r, op, name if op != "diagnostics" else "", *args)

        if op == "effects":
            z[op] = any(
                e["kind"] == kind
                and any(s["path"] == path and s["line"] == site for s in e["chain"])
                for e in v["effects"]
            )
        elif op == "diagnostics":
            z[op] = [len(v["items"]), v["truncated"]]
        else:
            z[op] = [hit(v, caller, cl), len(v["items"]), v["truncated"]]
    q = {"root": str(d / r), "name": name, "op": "definitions", "file": path}
    req = {
        "id": 1,
        "method": "tools/call",
        "jsonrpc": "2.0",
        "params": {"name": "astlynx", "arguments": q},
    }
    res = json.loads(
        sp.check_output([a, "mcp"], input=(json.dumps(req) + "\n").encode())
    )
    z["mcp"] = hit(json.loads(res["result"]["content"][0]["text"]), path, line)
    f = d / r / ("astlynx_probe." + ext)
    assert not f.exists()
    try:
        f.write_text(body + "\n")
        added, t, _ = query(r, "effects", "astlynx_probe")
        z["added_ms"] = t
        z["before"] = [e["kind"] for e in added["effects"]]
        f.write_text(
            body.split("Instant::")[0] + "42; }"
            if ext == "rs"
            else body.replace("time.time()", "42")
            .replace("Date.now()", "return 42")
            .replace('File.ReadAllText("x");', "return;")
        )
        changed, t, _ = query(r, "effects", "astlynx_probe")
        z["change_ms"] = t
        z["after"] = [e["kind"] for e in changed["effects"]]
    finally:
        f.unlink(missing_ok=True)
    z["deleted"] = not query(r, "definitions", "astlynx_probe")[0]["items"]
    status = query(r, "status")[0]
    z["warm_parsed"] = status["parsed"]
    z["delta"] = status["delta"]
    print(json.dumps(dict(repo=r, **z)), flush=True)
    return z


def verify(r):
    n, p, l, *_ = cases[r]
    v = query(r, "definitions", n)[0]
    return r, any(i["path"] == p and i["line"] == l for i in v["items"])


def checkout(repo, rev):
    name = repo.split("/")[-1]
    root = d / name
    source = os.environ.get("ASTLYNX_FIXTURES")
    url = (
        str(Path(source).resolve() / name)
        if source
        else f"https://github.com/{repo}.git"
    )
    sp.run(["git", "init", "-q", root], check=True)
    for args in [
        ["fetch", "--depth=1", "--quiet", url, rev],
        ["checkout", "--quiet", "--detach", rev],
    ]:
        sp.run(["git", "-C", root, "-c", "core.hooksPath=/dev/null", *args], check=True)


def run():
    for repo, rev in repos.items():
        checkout(repo, rev)
    try:
        # Start the daemon before timing the first index.
        query("tokio", "dependency", "missing-probe", "unused")
        for r in cases:
            result, t, _ = query(r, "index")
            print(json.dumps(dict(repo=r, first_index_ms=t, **result)), flush=True)
            assert (
                result["delta"] == 0
                and result["base"]
                == repos[next(p for p in repos if p.endswith("/" + r))]
            ), r
        sp.run([a, "stop"], check=True, capture_output=True)
        print(
            json.dumps({"sqlite_bytes": (d / "db/ledger-v1.sqlite").stat().st_size}),
            flush=True,
        )
        for r in cases:
            z = probe(r)
            assert z["mcp"] and z["definition"] and z["effects"], z
            assert all(z[k][0] for k in ("references", "callers", "impact")), z
            assert (
                z["before"] == (["fs.read"] if r == "aspnetcore" else ["time"])
                and not z["after"]
                and z["deleted"]
            ), z
            assert z["warm_parsed"] == z["delta"] == 0, z
        sp.run([a, "stop"], check=True, capture_output=True)
        with cf.ThreadPoolExecutor(5) as pool:
            restart = dict(pool.map(verify, cases))
        print(json.dumps({"restart": restart}))
        assert all(restart.values())
    finally:
        sp.run([a, "stop"], check=False, capture_output=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        d = Path(tmp).resolve()
        os.environ["ASTLYNX_HOME"] = str(d / "db")
        os.environ["GIT_LFS_SKIP_SMUDGE"] = "1"
        run()
