# Architecture and extensions

## Request and snapshot

The CLI and newline-delimited MCP bridge connect to a private Unix socket in `~/.astlynx` by default. Set `ASTLYNX_HOME` to an absolute, private, short directory outside all source trees for another namespace. The daemon holds an exclusive lock for its lifetime. A disconnected client reconnects on the next query. A stale socket is replaced only by the lock holder. A daemon serves one local account. Do not share its data directory with other users. Index rows contain excerpts of source and previews contain edit text.

1. Canonicalize the required root. No active project is stored on the server. A library client can construct `Ledger::new(private_existing_directory)` and pass a JSON request to `query`.
2. Read Git prefix and HEAD. A shared baseline maps this revision and prefix to tracked paths and Git blob IDs. Unborn or non-Git roots use the first observed snapshot. For Git roots with a commit, delta combines changed source paths from Git diff against HEAD with indexed paths absent from the baseline. This respects Git line-ending rules and includes staged changes. A tracked file excluded by size alone does not count as a deletion. A changed tracked path can count even when its contents cannot be parsed. Git configuration and filters can affect results. A rename counts as removal plus addition.
3. Walk source files using ignore rules within the root, restore tracked files matching ignore patterns from the Git index and skip symlinks, .git, target, node_modules, .venv, __pycache__, obj, dist, .next and .cache. UTF-8 files over 2 MiB and invalid source encodings are reported as skipped. Non-UTF-8 paths can fail a request. Metadata stamps include inode, length, change and modification times. On a changed stamp, hash bytes and look up a grammar/version-specific BLAKE3 key. A miss parses one file with Tree-sitter, persists flat facts, then drops the tree. The materialized path map for each root includes unchanged paths for fast joins. Only facts are shared by content. This costs O(paths per checkout) extra metadata and an O(files + directories) metadata pass per request by default.
4. Compare graph summaries. Invalidate memoized traces that read affected definitions, including previously missing targets. File deletion invalidates readers of the old blob. A change to HEAD, observed configs, lockfiles, skipped paths, RUSTUP_TOOLCHAIN or VIRTUAL_ENV resets root memos. The config list is in [index.rs](../src/index.rs). Arbitrary installed dependency changes and compiler binaries are outside the parser fingerprint. LSP answers are never reused across sessions. Restart after changing daemon environment. Run verify if filesystem stamps are unreliable.
5. Readers share WAL snapshots. A deferred transaction losing a write race retries with an immediate writer transaction. Concurrent external writes can race a scan. The next request reconciles again. A rename preview compares full content generations on both sides of the LSP call. Apply rehashes the workspace and every affected document, validates non-overlapping identifier ranges, stages replacements beside originals and checks again before persistence. Avoid external writes during apply. Tokens are local content hashes. There is no global filesystem transaction, rollback, collision proof or guarantee the server found every reference.

The in-memory directory cache holds up to 12 root plans and 180,000 combined path and guard entries per Ledger. The daemon checks directory stamps, ignore files, the Git index and local exclude file. A changed guard, missing file or branch change triggers rediscovery. Every default reuse also stats each candidate source and configuration file. Large scans split metadata checks across four threads per request. Default queries never rely on notification delivery. Verify, rename and apply always rediscover files and hash contents. A cold daemon, file creation, deletion and atomic editor saves can therefore cost more than an in-place edit. On filesystems with unreliable timestamps, use verify. Use Ledger::new when constructing a library instance.

[Watched parser reads](cli.md#faster-repeated-reads) register FSEvents on macOS or inotify on Linux before scanning. A Ledger retains up to four recursive watchers. Events from ignored trees can cause extra scans. Large directory trees consume Linux watch slots. A change, overflow, backend error or five-second expiry prevents reuse and triggers rediscovery on demand. Unsupported platforms and registration failures scan on every request. HEAD and language identity are checked on each lookup. A random token in the same SQLite transaction ties a watch to the indexed path map across concurrent requests, rollbacks and cleanup. On a watch hit, resolution can still read live configuration and packages. New memos from that request are rolled back to avoid sharing mixed results with default queries. External Git metadata, network filesystems and edits through hard links can escape notifications. Reconciliation uses the normal file stamps. Use verify when stamps are unreliable.

To measure round trips, run `python3 scripts/bench_batch.py` after a release build, or set `BIN` to another build. The script compares identical results for five separate calls, a batch and a watched batch. It reports median wall time, hit counts and stale reads after creates, edits, atomic saves and deletes in an isolated project. Set `FILES` and `ROUNDS` to adjust the workload.

SQLite stores each content digest in the blob catalog. Facts refer to an integer primary key stable across VACUUM. Reference rows use the name index and are omitted from the owner index. Schema version 1 migrates existing facts transactionally on first open, preserving blob identities, snapshots and library units. A failed migration rolls back. Do not mix old and new binaries on a shared database. The optional compact operation runs VACUUM followed by a WAL checkpoint across all roots.

SQLite cache is capped at about 8 MiB per connection. Each root retains up to 256 effect memos. Old blobs are collected by clean. SQLite may retain free pages. Unused previews remain in the private directory until removed. Use a separate data directory for sensitive runs and retire it after stopping its daemon. No source or project is uploaded by Astlynx.

`ASTLYNX_WORKERS` controls concurrent request slots (default 6, range 1–32). One semantic worker runs at a time. By default each request starts a server on demand and unloads its process group immediately. [Session reuse](cli.md#reusing-a-language-server) can retain one worker between requests.

### Language server sessions

Each Ledger has a single serialized slot. An opted-in query fingerprints the canonical checkout root, language ID, selected provider (including arguments and effective initialization options), process tree limit, executable path and file stamp, and workspace metadata before starting or reusing a process. The walk includes ignored files and installed dependencies under the root. It skips `.git`. A broken link or a link outside the scanned tree disables reuse. In-tree targets are already covered by the walk. It hashes paths, device and inode numbers, sizes, change times and modification times. An error, more than 500,000 entries or a scan exceeding the two-second budget disables reuse for that request. The budget is checked between entries. Large trees can cost more to scan than a fresh start.

The client checks the open document against its content hash before querying the same URI again. Switching documents closes the previous buffer and opens the new file from disk. Every query resets its deadline and counters and uses fresh wire IDs. A failed request discards the worker. Apply clears the slot and excludes LSP requests while writing. Idle cleanup checks once per second and releases the whole process group after 30 seconds idle or five minutes of session age. Active requests finish under their own deadline. Stopping the daemon releases the slot before acknowledging shutdown.

External dependencies loaded without a workspace symlink, compiler installations, unreliable file stamps and concurrent changes can escape detection. Use cold requests when those inputs change. Restart the daemon for changes to its environment. A warm provider can still be indexing. Reference completeness remains unknown, and every rename preview and approved apply retains its usual validation.

### Memory limits and provider failures

The daemon checks the combined RSS of itself and its descendants with `ps` during long scans and LSP waits. Each operation chooses a soft limit. Concurrent requests share the same process tree, so one request can hit its limit because of another. Sampling can miss peaks, shared pages can count twice, helpers can detach and `ps` can be unavailable. The benchmark independently includes CLI processes.

| Workspace size | Process tree target | Automatic tsserver old space at full target |
| --- | ---: | ---: |
| Under 2,500 files | 2,048 MiB | Node default |
| 2,500–9,999 files | 5,120 MiB | 4,096 MiB |
| 10,000 files or more | 10,240 MiB | 8,192 MiB |

Indexing counts discovered source and configuration entries. Rename uses the indexed file count for the provider. Direct LSP requests and `doctor` estimate size from recognized files in an ignore-aware walk capped at 100,000 entries. The estimate can miss tracked files under ignored directories.

Automatic limits for all project sizes are capped at one quarter of physical RAM. macOS must report normal memory pressure. Linux also caps these limits at half of available memory and checks visible cgroup v2 memory limits and remaining quota using the same fractions. Unknown host capacity, legacy cgroup memory controls or elevated macOS pressure keep the base limit. A measured ceiling below 2,048 MiB also reduces the small-project limit. These checks are snapshots. Use a smaller explicit cap on constrained hosts.

Set `ASTLYNX_MIB` in MiB before starting the daemon to pin the tree limit for all projects, even above automatic ceilings. `SEMLEDGER_MIB` remains a fallback. Run `astlynx stop` before changing the daemon environment. For providers marked `tsserver`, Astlynx requests 80% of the smaller of the workspace target and the effective tree limit when both exceed 2,048 MiB. An explicit [maxTsServerMemory initialization option](https://github.com/typescript-language-server/typescript-language-server/blob/master/docs/configuration.md#initializationoptions) or a Node heap limit in `NODE_OPTIONS` disables the automatic heap setting. The tree guard remains independent. No provider file or environment variable is rewritten.

Inspect `memory.tree_mib` and `memory.source` in JSON from `doctor`, `index`, `status`, `verify` and successful semantic responses. A source of `pressure_or_unknown` means the host check prevented an increase. `host_limited` means the measured ceiling reduced the target. Successful semantic responses also report sampled `tree_peak_mib` and, when set, the requested `memory.tsserver_mib`. A process-tree budget error includes the phase, RSS and limit. A provider can exhaust its heap below that limit. Recognized fatal signatures in error-level LSP log or show messages, error responses and stderr produce an out-of-memory reason in `unavailable`. Astlynx does not increase limits and retry after a failure. Narrow the root or project first. If RAM permits, leave room for the daemon and compiler helpers when adjusting the tree and heap limits.

## Syntax recovery

Tree-sitter provides facts. For TypeScript and TSX files with an error or missing node, Oxc independently parses the source. When Oxc accepts the file, diagnostics return the recovery positions in partial_extraction with a separate coverage_truncated flag. The affected subtree can still lack facts. When both parsers report problems, the syntax candidates retain Tree-sitter locations. Depth-limit sites always indicate partial extraction. Parser fact version 7 invalidates older cached traces on the next scan. It covers hoisted functions, deletes and private names in the [JS and TS behavior annotations](inspect.md#js-and-ts-evidence).

## Inspect walk

For JavaScript and TypeScript, [inspect](inspect.md) does not use stored effect facts. It parses the declaration at query time and walks it in evaluation order.

| Module in src/flow | Responsibility |
| --- | --- |
| unit, resolve, types | parsed files, and which declaration a name, member or type refers to |
| walk, expr, names | statements, expressions, reads and writes |
| calls, enter | call targets, argument bindings, memo of repeated calls, callbacks |
| library, builtin | effects of platform objects and imported packages |
| state | writers, uses and escapes of a binding |
| summary, source, card | effect counts, order, source excerpts and the card |

One query parses at most 48 files and 8 MiB of source from the indexed snapshot. It adds no index data. Other languages use the syntax trace below.

## Evidence

An effect trace uses breadth-first traversal, at most 256 expanded symbols, depth 32, a bounded queue and a target of 256 sites. Limit hits are reported as incomplete. After every symbol was visited once, further paths to the same symbols are replayed within the same bounds, so a guarded and an unconditional call stay separate. `repeated_paths_omitted` counts paths beyond the bound. It never hides a kind of effect. Cycles collapse. Names are exact. JavaScript and TypeScript calls retain the source module of named and default imports. Local traversal follows named and aliased exports, including local export lists, imports forwarded through an export list, and chains of star exports. A named export takes precedence over stars. Resolution stops at conflicting targets, missing modules or a budget of 64 export edges. A visited file and name pair breaks cycles. Reverse queries consider up to 64 candidate spellings and check each import against its destination. For example, given `export {persist as save} from './storage'` and `import {save as run} from './index'`, query `callers persist` to find the call to `run()`. For effect traces, bare imports without a local match enter the installed package resolver. Unresolved imports remain external boundaries with unknown effects. Callees still list these sites. Reverse queries exclude them from local callers. Re-export changes invalidate root memos. Traces also track names used at intermediate barrels. Adding or removing paths invalidates traces that depended on import resolution. Runtime .js, .jsx, .mjs and .cjs specifiers can map to matching TypeScript source extensions. Resolution requires a single indexed file per candidate and a unique top-level declaration there. A file-scoped query bypasses the name-only memo. Unqualified calls prefer same-file declarations. Python secrets.choice, randbelow, randbits and token generators are inferred as random when a plain module-level import secrets is present. Aliases, rebinding and shadowing require semantic verification.

### TypeScript and JavaScript workspaces

Each import uses the nearest directory with a `tsconfig.json`, `jsconfig.json` or fallback `tsconfig.base.json`, in that order. JSONC comments, trailing commas, relative string `extends` chains (up to 32 files), `baseUrl` and single-wildcard `paths` are supported. A child paths table replaces the parent table. Without a base URL, targets are relative to the declaring config. An exact pattern wins over wildcards. Candidate files are tried in target order. Changes to inherited files inside the root participate in cache invalidation even when their names do not start with tsconfig.

The root `pnpm-workspace.yaml` packages list or the root npm/Yarn `workspaces` array or `workspaces.packages` list selects package directories. Exclusion globs win. A duplicate package name cannot resolve locally. The resolver checks explicit package exports, including subpaths, wildcards and source, import and default conditions. Without an exports map it tries source, module, main and conventional index files. Only indexed source files qualify. Use a language server to check project references, package-based or array inheritance, default and namespace aliases, custom conditions, generated output and runtime package manager resolution.

Named first arguments to common array and promise methods and React effect, memo and callback hooks can add possible call edges. Registration does not prove execution. The same applies to simple identifier defaults and const object dependencies used in the same function, such as `const deps = {write: persist}` followed by `deps.write()`. These edges require a known declaration or import. Check overrides, object mutation, shadowing, container wiring and callback timing manually.

Qualified targets without a model remain unknown. Cross-language matches, ambiguous definitions and missing dependencies are reported conservatively. Row queries show candidates, including qualified calls by terminal name. The engine does not model runtime dispatch, reflection, general import resolution, data flow, receiver types, macro expansion, execution order or path feasibility.

| Evidence | Meaning |
|---|---|
| proven | A particular syntactic operation exists at the reported site. Execution is still conditional. |
| inferred | A spelling, call edge, risk or server answer supports a hypothesis. |
| declared | A user model or contract made the claim. |
| unknown | No applicable evidence, unresolved boundary or analysis limit. |

Assignments can be local or repeat-safe. Compound updates, increments and repeated events warrant review. A database write alone leaves idempotence unknown. Web Crypto getRandomValues is inferred as randomness for crypto, window.crypto, self.crypto and globalThis.crypto. The receiver spelling is a heuristic. A transaction call does not establish coverage, isolation or rollback. Assertions indicate checks that might be disabled. No property query certifies purity or determinism. The possible-conflicts list reports declared positive guarantees with opposing risk evidence.

Place a data-only `.astlynx.json` in the queried root:

```json
{
  "models": {"orders.save": ["db.write"], "clock.read": ["time"]},
  "contracts": {
    "submit": {"purity": true, "idempotence": true, "invariants": ["amount > 0"]},
    "notify": {"effects": ["event"], "transactions": "after commit"}
  }
}
```

Models match the exact callee expression. Use db.read, db.write, network, fs.read, fs.write, event, mutation.assign, mutation.increment, time, random, error or transaction. Custom labels appear in traces. Only known labels drive the built-in property rules. Models override the corresponding traversal. Configuration is trusted data. Incorrect contracts can mislead readers.

## Providers

The following isolated setup matches the macOS smoke run. Use Node 24, .NET SDK 10 and Python 3. Run from the repository after building the release binary.

```sh
lab=$(mktemp -d)
npm install --prefix "$lab" typescript@5.9.3 typescript-language-server@6.1.0 pyright@1.1.414
dotnet tool install --tool-path "$lab/bin" csharp-ls --version 0.22.0
rustup component add --toolchain 1.91.0 rust-analyzer rust-src
export RUSTUP_TOOLCHAIN=1.91.0
export PATH="$lab/node_modules/.bin:$lab/bin:$PATH"
python3 scripts/live.py
```

TypeScript 7.0.2 lacked the tsserver.js expected by this provider. A workspace TypeScript installation takes precedence over the sibling npm installation. The TypeScript provider sets tsserver.useSyntaxServer to never. This waits for semantic resolution on cold starts, including references and cross-file definitions. A syntax-only server can return a nonempty import location before the project loads. Expect higher startup cost and potentially higher RSS on large configured workspaces. The direct Rust worker needs a usable rust-analyzer proxy or executable in PATH. On startup the client requests UTF-16, checks static capabilities, handles configuration requests, push diagnostics and pull diagnostics, and retries transient content-modified errors with a deadline. Server versions come from initialization, a nearby npm manifest or a configured fallback. Missing information is null. Dynamic registration, interactive server requests and all provider-specific initialization settings are not fully supported.

The trusted daemon directory can contain `providers.json` with an ordered list. No shell is involved. The first matching successful provider wins, followed by built-in candidates. Frontends cannot supply an arbitrary executable. Example:

```json
[
  {"language":"python","command":"basedpyright-langserver","args":["--stdio"]},
  {"language":"python","command":"/opt/tools/pyright-langserver","args":["--stdio"],"version":"1.1.414"}
]
```

## Language extensions

The CLI discovers bundled directories and explicitly installed [language packages](languages.md). A request holds one immutable snapshot. The loader reads manifests, shares the package across grammar variants and lazily initializes one parser per active variant. A mutex serializes parsing within a variant. Trees live only for extraction. Replacing a package changes scan and memo keys. Unchanged language blobs remain reusable. The embedded directories and installed packages share validation, queries, models and provider handling.

Rust library clients can also attach an in-process dialect with a native callback. This legacy interface requires recompiling the client. Use a fresh module ID when changing native extraction semantics. The [integration test](../tests/e2e.rs) checks the line and a missing provider.

```rust
use astlynx::{Ledger, parser::Module};
let mut ledger = Ledger::new(private_directory);
ledger.modules.push(Module {
    id: "demo",
    extract: None,
    extensions: &["pys"],
    grammar: || tree_sitter_python::LANGUAGE.into(),
    definitions: &["function_definition"],
    calls: &["call"],
});
```

Supply a Tree-sitter grammar compatible with the pinned API. The generic visitor expects name fields and function, constructor, macro or type fields on call nodes. For other conventions set extract to a function taking the root node, source string and mutable fact vector. It can replace or augment the generic facts before the AST is dropped. The test overrides the signature through that hook. The storage and daemon protocol are independent of these rules.

## Installed packages

A direct `dependency` query skips the workspace scan. Each query creates an independent oxc_resolver instance. Resolution starts at the importer directory or the project root. It uses package exports and subpaths with Node and import conditions, then module and main fields where applicable. Require mode selects Node and require conditions and the main field. The mode applies throughout a trace. Canonical library files must remain under the requested root inside a node_modules directory. This supports local pnpm links. Hoisted packages outside the root, browser or bundler overrides, mixed resolution modes and Yarn PnP may need other tooling.

Tree-sitter extracts top-level definitions, static ESM bindings, re-exports and simple CommonJS assignments. The traversal follows named functions, direct calls and supported aliases across modules. Computed exports, runtime require bindings, namespace method dispatch, closures and minified wrappers can hide or misattribute calls. Star re-exports may require inspecting several branches. Only one representative chain is expanded per resolved symbol. A runtime file is authoritative for syntax. Declaration-only files are excluded. Local v3 source maps up to 4 MiB inside the package and inline base64 maps can supply an original definition location and embedded source excerpt. Original columns use one-based UTF-16 units. Map data may be stale. URLs are never fetched.

Each trace is limited to 48 runtime files, 2 MiB per file, 8 MiB total runtime source, 256 resolution attempts, 16 re-export hops, 64 library definitions and 192 library call sites. Check `truncated`, `partial_extraction` and unknown events before drawing conclusions. The byte counter excludes manifests and maps. Resolution and hashing repeat on each request so package installation, patches, deletion and symlink changes can affect the next trace without a lockfile change. Aggregate traces that attempted package resolution bypass the project memo. SQLite shares up to 2,048 parsed library units in insertion order, keyed by extractor revision, language, package name, version and content digest. Root references allow `clean` to collect unshared units. Paths and resolved edges stay query-local.
