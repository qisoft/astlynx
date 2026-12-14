# Measurements • 2026-12-14

Single run on Apple silicon, macOS Darwin 27 arm64, Rust 1.91.0 release, local APFS. See [raw per-client timings](results.jsonl). Reproduce from the repository with Git, rg, ps, Python 3 and the [optional servers](architecture.md#providers) for the last two commands.

```sh
cargo build --release --locked
SEMLEDGER_MIB=2048 FILES=5000 ROUNDS=20 python3 scripts/bench.py
SEMLEDGER_MIB=2048 FILES=200 ROUNDS=20 SEMANTIC=1 python3 scripts/bench.py
python3 scripts/live.py
```

Each root contains N generated TypeScript files with 11 functions per file and a ten-hop chain. The script creates real detached Git worktrees. Independent projects vary a comment in every file, preserving the graph while preventing blob sharing. Separate means one fresh daemon and database for each of the same five worktrees. All clients in a batch start concurrently. Fresh database indexing excludes daemon startup, project creation and Git checkout. OS caches are not purged. One uncached trace precedes 20 warm rounds per root. Each root then receives a single external edit to its leaf. The update includes reconciling and checking the new transitive effect. Latencies include CLI launch and IPC. Warm percentiles use nearest ranks on 20 or 100 individual requests. Cold and update figures below show the slowest client in a single batch.

## Syntax and effects • 5,000 files per root

| Configuration | Cold max ms | Warm p50 / p95 ms | Update max ms | Peak RSS MiB | Disk MiB | Parsed / reused |
|---|---:|---:|---:|---:|---:|---:|
| One | 1,370 | 31.5 / 32.9 | 38.1 | 24.6 | 70.97 | 5,000 / 0 |
| Five shared | 2,068.7 | 58.1 / 74.5 | 237.2 | 71.0 | 81.07 | 5,000 / 20,000 |
| Five separate | 1,928.1 | 49.3 / 54.6 | 61.6 | 131.3 | 354.86 | 25,000 / 0 |
| Five independent, shared daemon | 8,384.1 | 56.9 / 62.8 | 408.0 | 82.5 | 354.04 | 25,000 / 0 |

The shared store saved about 77% of logical disk bytes on identical worktrees. Independent cold indexes queue behind SQLite's single writer. Sharing also increased tail latency on updates. The daemon still walks paths on each request.

The exact definition response was 206 bytes of JSON. The transitive trace was 1,611 bytes. A literal `rg -n leaf_0 .` returned 182,882 bytes because the fixture deliberately mentions that spelling in every file's comment. This illustrates selectivity on noisy input. It is not a general token reduction factor or a speed comparison against a tuned regex.

## With TypeScript language servers • 200 files per root

Same sequence, then one real definition request per client using typescript-language-server 6.1.0 and TypeScript 5.9.3. Peak covers the entire run. The LSP column reports the slowest semantic response including server startup.

| Configuration | LSP max ms | Tree peak MiB | Disk MiB |
|---|---:|---:|---:|
| One | 353.8 | 491.7 | 2.87 |
| Five shared | 1,714.8 | 574.2 | 3.30 |
| Five separate | 833.9 | 2,651.5 | 14.34 |
| Five independent, shared daemon | 1,723.0 | 587.5 | 13.97 |

Five separate daemons together exceeded 2 GiB and stayed below 4 GiB. Each had its own 2 GiB budget. One shared daemon serialized semantic requests and stayed below 2 GiB here. A separate 64 MiB smoke run returned a memory-budget error and released the TypeScript worker. These are small language projects. No upper bound on a real solution follows from these numbers.

RSS is the sum for live daemon, CLI and descendant PIDs sampled with ps at 25 ms sleeps plus collection overhead. Transient peaks can be missed and shared pages double-counted. The Python harness, pre-existing system services and build processes are excluded. Disk is the summed length of regular files in daemon state after queries, including any remaining WAL. It excludes dependencies and working trees.

## Live provider checks

On macOS, each row passed CLI definition pointing to line 1, MCP references including the line 2 call, preview with unchanged source, and applying two identifier changes. The times are single CLI definition samples in seconds from separate tiny source fixtures. The MCP client exercised JSON-RPC over real stdio. No agent settings or hosted integrations were changed.

| Input | Provider | Seconds |
|---|---|---:|
| TS / TSX | typescript-language-server 6.1.0 | 0.56 / 0.36 |
| JS / JSX | typescript-language-server 6.1.0 | 0.34 / 0.35 |
| Python | Pyright 1.1.414 | 0.34 |
| Rust | rust-analyzer 1.91.0 | 4.05 |
| C# | csharp-ls 0.22.0.0, .NET SDK 10.0.404 | 2.98 |

The TypeScript fixture additionally rejected a stale token and returned diagnostic 2322 for a deliberate type error. The scripts do not establish completeness on monorepos, cross-language bindings, multi-file rename atomicity or semantic diagnostics for every provider. The recorded benchmark build precedes the optional custom extractor hook. All built-in grammars leave that hook disabled.
