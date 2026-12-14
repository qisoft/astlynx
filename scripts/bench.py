"""Matched workloads. Requires git, ps, rg and a release build."""

import concurrent.futures as cf
import json, math, os, subprocess as sp, tempfile, threading, time
from pathlib import Path

BIN = Path(os.getenv("BIN", "target/release/semledger")).resolve()
N = int(os.getenv("FILES", "1000"))
ROUNDS = int(os.getenv("ROUNDS", "20"))


def git(root, *args):
    sp.run(
        [
            "git",
            "-C",
            root,
            "-c",
            "user.name=Sample",
            "-c",
            "user.email=test@example.invalid",
            *args,
        ],
        check=True,
        stdout=sp.DEVNULL,
    )


def corpus(root, prefix):
    root.mkdir()
    git(root, "init", "-q")
    for n in range(N):
        name = f"{prefix}_{n}"
        text = f"// leaf_0 example {name}\nexport function leaf_{n}() {{ db.insert({n}); }}\n"
        for j in range(10):
            callee = f"step_{n}_{j - 1}" if j else f"leaf_{n}"
            text += f"export function step_{n}_{j}() {{ {callee}(); }}\n"
        (root / f"{n}.ts").write_text(text)
    if os.getenv("SEMANTIC"):
        (root / "tsconfig.json").write_text('{"compilerOptions":{"noEmit":true}}')
    git(root, "add", ".")
    git(root, "commit", "-qm", "fixture")


def sample(pids, done, peaks):
    while not done.is_set():
        tree = {}
        for line in sp.check_output(
            ["ps", "-axo", "pid=,ppid=,rss="], text=True
        ).splitlines():
            pid, ppid, rss = map(int, line.split())
            tree[pid] = ppid, rss
        queue = set(pids)
        while True:
            new = {p for p, (parent, _) in tree.items() if parent in queue} - queue
            if not new:
                break
            queue.update(new)
        peaks.append(sum(tree.get(p, (0, 0))[1] for p in queue) / 1024)
        done.wait(0.025)


def run(label, roots, separate):
    with tempfile.TemporaryDirectory() as state:
        homes = [Path(state) / str(i if separate else 0) for i in range(len(roots))]
        envs = [dict(os.environ, SEMLEDGER_HOME=str(h)) for h in homes]
        servers = [
            sp.Popen([BIN, "serve"], env=envs[i]) for i in range(len(set(homes)))
        ]
        pids = {p.pid for p in servers}
        done = threading.Event()
        peaks = []
        watch = threading.Thread(target=sample, args=(pids, done, peaks))
        watch.start()
        try:
            for h in homes:
                for _ in range(500):
                    if (h / "sock").exists():
                        break
                    time.sleep(0.01)

            def query(i, op, *args):
                t = time.perf_counter()
                p = sp.Popen(
                    [BIN, op, roots[i], *args, "--json"], env=envs[i], stdout=sp.PIPE
                )
                pids.add(p.pid)
                data = p.communicate()[0]
                pids.discard(p.pid)
                assert p.returncode == 0
                return (time.perf_counter() - t) * 1000, len(data), json.loads(data)

            with cf.ThreadPoolExecutor(len(roots)) as pool:

                def batch(*args):
                    return list(pool.map(lambda i: query(i, *args), range(len(roots))))

                cold = batch("index")
                first = batch("effects", "step_0_9")
                assert all(x[2]["effects"][0]["kind"] == "db.write" for x in first)
                warm = [
                    x[0] for _ in range(ROUNDS) for x in batch("effects", "step_0_9")
                ]
                for root in roots:
                    f = root / "0.ts"
                    f.write_text(f.read_text().replace("db.insert", "db.select"))
                update = batch("effects", "step_0_9")
                assert all(x[2]["effects"][0]["kind"] == "db.read" for x in update)
                narrow = batch("definitions", "leaf_0")
                search = sp.check_output(["rg", "-n", "leaf_0", "."], cwd=roots[0])

                lsp_ms = []
                if os.getenv("SEMANTIC"):
                    col = (roots[0] / "0.ts").read_text().splitlines()[2].index(
                        "leaf_0"
                    ) + 1
                    responses = batch("lsp", "0.ts", "3", str(col), "definition")
                    assert all(x[2].get("result") for x in responses), responses
                    lsp_ms = [round(x[0], 1) for x in responses]

                def pct(seq, p):
                    return round(sorted(seq)[math.ceil(len(seq) * p / 100) - 1], 1)

                print(
                    json.dumps(
                        dict(
                            case=label,
                            files=N,
                            lsp_ms=lsp_ms,
                            requests=len(warm),
                            cold_ms=[round(x[0], 1) for x in cold],
                            first_trace_ms=[round(x[0], 1) for x in first],
                            warm_p50_ms=pct(warm, 50),
                            warm_p95_ms=pct(warm, 95),
                            update_ms=[round(x[0], 1) for x in update],
                            peak_mib=round(max(peaks), 1),
                            samples=len(peaks),
                            disk_mib=round(
                                sum(
                                    p.stat().st_size
                                    for p in Path(state).rglob("*")
                                    if p.is_file()
                                )
                                / 2**20,
                                2,
                            ),
                            reused=sum(x[2]["reused"] for x in cold),
                            parsed=sum(x[2]["parsed"] for x in cold),
                            definition_bytes=narrow[0][1],
                            rg_bytes=len(search),
                            trace_bytes=first[0][1],
                        )
                    ),
                    flush=True,
                )
        finally:
            done.set()
            watch.join()
            for i, p in enumerate(servers):
                sp.run([BIN, "stop"], env=envs[i], stdout=sp.DEVNULL)
                p.wait()
            for root in roots:
                git(root, "restore", "0.ts")


with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp).resolve()
    origin = base / "w0"
    corpus(origin, 0)
    roots = [origin]
    for i in range(1, 5):
        dest = base / f"w{i}"
        git(origin, "worktree", "add", "-q", "--detach", dest)
        roots.append(dest)
    run("one", roots[:1], False)
    run("five", roots, False)
    run("separate", roots, True)
    projects = [origin]
    for i in range(1, 5):
        projects.append(base / f"p{i}")
        corpus(projects[-1], i)
    run("independent", projects, False)
