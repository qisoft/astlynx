# Astlynx on five open-source repositories

## Follow-up after the fixes

The follow-up used the same revisions, machine, query targets and sampling procedure as the baseline below. A fresh database indexed 69,425 files. The six additional files were tracked but matched ignore patterns. The combined SQLite file was 2,826,760,192 bytes (2.63 GiB, down 69% from 8.43 GiB). This excludes transient WAL files. A separate migration check on a Tokio database created by the old binary reused all 816 paths without parsing. Running `compact` reduced its allocated pages from 121,782,272 to 33,755,136 bytes and SQLite integrity_check returned ok.

| Repository | First index (s) | Peak RSS (MiB) | Definitions, 5 runs (ms) | Median (ms) | Edit to effects (ms) | New file to effects (ms) |
|---|---:|---:|---|---:|---:|---:|
| tokio | 1.5 | 31.9 | 108, 21, 19, 18, 16 | 19 | 23 | 59 |
| django | 5.54 | 51.5 | 184, 19, 21, 21, 20 | 21 | 20 | 159 |
| webpack | 12.83 | 163.8 | 2225, 124, 111, 113, 115 | 115 | 135 | 1824 |
| aspnetcore | 34.65 | 368.0 | 529, 53, 54, 57, 56 | 56 | 59 | 236 |
| vscode | 109.23 | 329.1 | 447, 59, 58, 60, 57 | 59 | 58 | 319 |

All five known sites were found by definitions over CLI and MCP, references, callers and impact. Effects included the expected kind and location for each row. VS Code now resolves randomChance through the relative .js import in searchService.ts at line 357. Django now classifies secrets.choice as inferred randomness. For the two ambiguous names the check explicitly selected the implementation file.

```sh
astlynx effects "$vscode" randomChance --from src/vs/base/common/numbers.ts
astlynx effects "$aspnetcore" ResolveFileBasedApp --from src/Tools/Shared/SecretsHelpers/ProjectIdResolver.cs
```

All clean roots reported zero delta, including after probe deletion. The same five large files were still explicitly skipped. All five concurrent clients found their expected definition after daemon restart. Unscoped duplicate names still return unknown effects. The metadata cache raises resident memory and a directory change still triggers discovery. This is most visible in webpack's first query after restart and its new-file timing. The table shows individual local measurements. It is not a service-level guarantee.

A second run using the checked-in runner and fresh local clones also passed every assertion. Median lookup times in table order were 19, 25, 127, 52 and 60 ms. Its database occupied 2,825,846,784 bytes. The two runs used the same revisions with different temporary paths and filesystem cache states.

Run the pinned regression suite from the Astlynx checkout with Git and Python 3. It fetches five repositories into temporary folders, skips Git LFS downloads, builds no upstream code, and uses an isolated database. To reuse local Git objects, set ASTLYNX_FIXTURES to a directory containing clones named tokio, django, webpack, aspnetcore and vscode. The script emits JSON lines with elapsed times and correctness checks. The RSS column above was sampled separately with ps.

```sh
cargo build --locked --release
python3 scripts/oss.py
```

## Baseline before the fixes

Local snapshot of Astlynx `8d09243` on macOS 27.0.1, Apple M4 Pro, release profile, 2,048 MiB soft guard. Each link pins a shallow checkout to the exact Git revision. No dependency installation, repository build or language server was involved.

### Measurements

One new private data directory and one running daemon. The first index of each root ran sequentially in the order below. Filesystem caches were left intact. RSS samples cover the daemon and its descendants at approximately 100 ms intervals, excluding the CLI. Later samples can include memory retained from earlier roots. The combined SQLite database was 8.43 GiB after indexing. Temporary WAL space was additional.

| Repository | Indexed files | First index (s) | Peak RSS (MiB) | Definitions, 5 runs (ms) | Median (ms) | Edit to effects (ms) |
|---|---:|---:|---:|---|---:|---:|
| tokio-rs/tokio | 816 | 2.43 | 26.1 | 93, 22, 22, 22, 21 | 22 | 24 |
| django/django | 3054 | 10.09 | 43.5 | 299, 101, 120, 107, 100 | 107 | 102 |
| webpack/webpack | 37969 | 22.99 | 94.3 | 4598, 1617, 1641, 1631, 1751 | 1641 | 1620 |
| dotnet/aspnetcore | 11189 | 51.46 | 325.2 | 911, 182, 153, 162, 160 | 162 | 178 |
| microsoft/vscode | 16391 | 232.21 | 259.5 | 628, 208, 213, 205, 208 | 208 | 220 |

Definition timings include CLI startup, socket communication, filesystem reconciliation, query and JSON output. The daemon restarted once before this phase. Each edit measurement is one CLI call immediately after removing a known effect from a temporary source file. Each probe was added and deleted in an isolated checkout. No tracked files were edited.

### Source checks

Each selected symbol had one expected definition and one known direct use. A hit means that the expected path and line appeared on the first page. These spot checks do not measure overall precision or recall.

| Symbol and definition | Known use | CLI definition | MCP definition | References | Callers | Impact |
|---|---|---|---|---|---|---|
| [poll_tick](https://github.com/tokio-rs/tokio/blob/c0187b1b035d88c25f42d1fc3e60011791ad8196/tokio/src/time/interval.rs#L461) | [interval.rs L444](https://github.com/tokio-rs/tokio/blob/c0187b1b035d88c25f42d1fc3e60011791ad8196/tokio/src/time/interval.rs#L444) | hit | hit | hit | hit | hit |
| [get_random_string](https://github.com/django/django/blob/3744cfd4f41dbab5ff5f96ebe5f94478c42031eb/django/utils/crypto.py#L67) | [csrf.py L56](https://github.com/django/django/blob/3744cfd4f41dbab5ff5f96ebe5f94478c42031eb/django/middleware/csrf.py#L56) | hit | hit | hit | hit | hit |
| [applyOutputDefaults](https://github.com/webpack/webpack/blob/a84b5db7c9d6dd6db768280d993f83e373f00d40/lib/config/defaults.js#L1637) | [defaults.js L436](https://github.com/webpack/webpack/blob/a84b5db7c9d6dd6db768280d993f83e373f00d40/lib/config/defaults.js#L436) | hit | hit | hit | hit | hit |
| [ResolveFileBasedApp](https://github.com/dotnet/aspnetcore/blob/048b60aee22ff151519b963270eaded2021f5e4f/src/Tools/Shared/SecretsHelpers/ProjectIdResolver.cs#L114) | [ProjectIdResolver.cs L53](https://github.com/dotnet/aspnetcore/blob/048b60aee22ff151519b963270eaded2021f5e4f/src/Tools/Shared/SecretsHelpers/ProjectIdResolver.cs#L53) | hit | hit | hit | hit | hit |
| [randomChance](https://github.com/microsoft/vscode/blob/2de9b7417d5825cfcea72f5da649d77d413fc261/src/vs/base/common/numbers.ts#L118) | [searchService.ts L357](https://github.com/microsoft/vscode/blob/2de9b7417d5825cfcea72f5da649d77d413fc261/src/vs/workbench/services/search/common/searchService.ts#L357) | hit | hit | hit | miss | miss |

### Observations

- All five roots returned the expected definition over stdio MCP and the CLI. After a second daemon restart, five concurrent CLI clients found the expected path and line in their respective roots. The second VS Code match was in the Copilot extension. Taking just the first result would have selected the wrong file.
- All five temporary probes produced the expected initial effect (file read in C#, time elsewhere), lost it after an edit and disappeared from definitions after deletion. The following status scan parsed zero files in every root. Git status was clean after testing.
- Tokio correctly reported time at interval.rs line 477. Webpack reported a file read at defaults.js line 1696. Django reported secrets.choice at crypto.py line 78 as unknown dispatch and missed randomness.
- ResolveFileBasedApp and randomChance each have two definitions in their respective roots. Effects reported ambiguity in both. The VS Code reference was present, but callers and impact missed the import. The resolver requires a globally unique name and does not substitute a TypeScript file for a relative .js import. Separate unambiguous controls found File.ReadAllText at src/Fuzzing/AspNetCoreFuzzing/Program.cs line 399 and Math.random at src/vs/base/common/ports.ts line 12.
- Some impact and diagnostics responses reached the default page limit. Diagnostics can include intentionally invalid fixtures and unrendered templates, including Django's i18n_catalog.js. Counts do not measure build failures.
- Clean Git checkouts produced nonzero index delta in webpack (2), ASP.NET Core (11) and VS Code (3). Across these roots, five files exceeded the 2 MiB limit, six tracked files matched ignore rules, and five ASP.NET Core JS files checked out with CRLF despite LF in Git. The index compares raw bytes and its filtered file set with Git objects. Do not interpret delta as a Git dirty-file count.
- Webpack had the slowest warm queries. Its 37,969 indexed files include many test fixtures. Each query reconciles the tree even when no new parsing is required. The measurements do not isolate the cost of each processing stage.

### Repeat the baseline checks

Check out the revisions linked above. Build Astlynx with cargo build --release --locked and point ASTLYNX_HOME at a new private directory outside the checkouts. Start astlynx serve, then run astlynx index ROOT --json in table order. Stop the daemon and issue five astlynx definitions ROOT SYMBOL --json calls per row. Compare references, callers, impact and effects against the linked sites. For MCP, send the same definitions query to the astlynx tool over stdio. Timing varies with hardware, caches and filesystem layout.
