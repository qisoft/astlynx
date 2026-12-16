# Measurements

## Labeled query quality • 2026-12-16

[The benchmark](../scripts/quality.py) writes ten TypeScript files to a temporary root and indexes them once with a fresh, isolated daemon. It runs six scripted tasks in order. The JSON report includes each command, ranked answers, missing and unexpected sites, negative hits, truncation, bytes and timings. These scores cover only the labels in this fixture. The [OSS probes](oss-validation.md) have no exhaustive ground truth.

Run from the repository root with Python 3 and the pinned Rust toolchain. Set `BIN` to compare another build against the same labels.

```sh
CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked -j 2
python3 scripts/test_quality.py
python3 scripts/quality.py > target/quality.json
```

Two local runs per binary on macOS 27.0.1 arm64, Rust 1.91.0 dev profile, Python 3.14.7. All counts and byte sizes repeated. Timing varied with machine load.

| Metric | Baseline `1fe8816` | Limit fix `bf06b26` |
|---|---:|---:|
| Precision | 20/22 (90.91%) | 22/24 (91.67%) |
| Recall | 20/25 (80%) | 22/25 (88%) |
| Recall@10 | 19/25 (76%) | 21/25 (84%) |
| Unknown effect rate | 2/5 (40%) | 2/5 (40%) |
| Explicit negatives returned | 2/9 | 2/9 |
| CLI requests | 13 | 13 |
| JSON bytes | 7,804 | 7,987 |
| Total query ms, runs 1 and 2 | 206.71, 480.98 | 208.58, 384.03 |

| Task after fix | Queries | JSON bytes | Run 1 ms |
|---|---:|---:|---:|
| Find users of storage.save | 3 | 913 | 50.12 |
| Trace writes through checkout and retry | 4 | 2,985 | 63.61 |
| Disambiguate two save functions | 2 | 1,705 | 30.68 |
| Inspect dynamic dispatch | 1 | 866 | 17.02 |
| Find the call in the third go method | 1 | 196 | 15.16 |
| Audit queue users | 2 | 1,322 | 31.99 |

Each label identifies a query, relative path, one-based line and symbol name (export name for aliases) or effect kind at the last chain site. Labels describe the intended task even when the query can only filter by spelling. For example, a caller of the unrelated theme function counts against precision when looking for users of storage.save.

- Sum counts across queries before dividing. Precision divides correct unique answers by all unique answers. Recall divides correct unique answers by all expected positives. Any unexpected concrete answer is a false positive, including hits on the listed negatives. Empty denominators yield JSON `null`.
- Recall@10 uses the same positive denominator and takes the first ten rows of each response before deduplication. The eleven enqueue callers exercise this cutoff and account for 11 of the 25 labels. A requested limit of one still scores against the full labels.
- Unknown rate divides events with `evidence=unknown` by all returned effect events, excluding property summaries. These abstentions occupy rank positions as `null` and make no concrete prediction. Empty traces add no events. Missing positives still count against recall.
- Bytes include all CLI stdout, including newlines. Time sums sequential wall times including process launch and IPC, excluding indexing, scoring and shutdown. Query counts and times describe fixed scripts. They do not measure an agent's reasoning time or establish a speedup.

The fix recovered `insert` after two empty methods and the local `flush` caller after two external calls. The two false positives both came from theme.save. The variable alias `const write = save` still lost the retry call in callers and impact, plus the write in effects. Ambiguous save and dynamic dispatch produced the two unknowns.

## Resource measurements • 2026-12-14

Single run on Apple silicon, macOS Darwin 27 arm64, Rust 1.91.0 release, local APFS. See [raw per-client timings](results.jsonl). Reproduce from the repository with Git, rg, ps, Python 3 and the [optional servers](architecture.md#providers) for the last two commands.

```sh
cargo build --release --locked
ASTLYNX_MIB=2048 FILES=5000 ROUNDS=20 python3 scripts/bench.py
ASTLYNX_MIB=2048 FILES=200 ROUNDS=20 SEMANTIC=1 python3 scripts/bench.py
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
