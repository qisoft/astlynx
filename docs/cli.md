# CLI and MCP reference

[Back to Astlynx](../README.md)

## Try it in a disposable project

```sh
root=$(mktemp -d)
cat > "$root/orders.ts" <<'TS'
function persist() { db.insert(42) }
function submit() { persist(); bus.emit("created") }
function handle() { submit() }
TS
astlynx index "$root"
astlynx definitions "$root" persist
astlynx impact "$root" persist
astlynx effects "$root" handle
astlynx idempotence "$root" handle --json
astlynx status "$root"
```

The trace links handle on line 3 to submit on line 2 and persist on line 1. The database write alone leaves repeat safety open. Emitting another event on retry is a separate risk. Edit the file in another process and repeat the query. By default each parser request checks file metadata.

## Commands

| Command after `astlynx` | Result |
|---|---|
| `edit ROOT JSON_ARRAY`, `edit ROOT -` | [Preview exact identifier edits](edits.md) at explicit positions across files, then use `apply ROOT TOKEN` after review |
| `batch ROOT JSON_ARRAY`, `batch ROOT -` | Read multiple parser queries on one generation, inline or from stdin |
| `find ROOT NAME --task TASK [--from FILE]` | [Definitions, calls and references](find.md) with source excerpts for locate, references, impact or read-only rename discovery |
| `route ROOT NAME --task TASK` | [Adaptive search](route.md) for location, references, impact or read-only rename analysis |
| `rename ROOT NAME NEW_NAME --preview [--from FILE]` | [Preview all replacements by symbol](rename.md) with a language server |
| `rename ROOT --apply TOKEN`, `apply ROOT TOKEN` | Write an approved plan and verify every changed file automatically |
| `symbols ROOT [NAME]`, `definitions ROOT NAME`, `references ROOT NAME` | Declaration and identifier candidates |
| `symbols ROOT [NAME] --save-result`, `definitions ROOT NAME --save-result` | [Save a declaration page](handles.md) for reuse in the same absolute root |
| `expand ROOT HANDLE [N]`, `impact ROOT --handle HANDLE [--item N]`, `rename ROOT --handle HANDLE [--item N] NEW_NAME` | Show source, check impact or preview a rename for one saved declaration |
| `imports ROOT`, `types ROOT [NAME]`, `implementations ROOT [NAME]` | Import statements, explicit annotations and inheritance candidates |
| `callers ROOT NAME`, `callees ROOT NAME`, `impact ROOT NAME` | Incoming, outgoing and transitive incoming call sites. Each accepts `--from FILE` and `--verify-lsp` |
| `diff ROOT [--base REF]`, `review ROOT [--base REF]` | Compare indexed sources to a Git commit. Review adds counts for the reported results |
| `impact ROOT --changed`, `effects ROOT --changed`, `tests ROOT --changed` | Select callers, symbol deltas or candidate tests. All accept `--base REF` |
| `path ROOT SOURCE TARGET [--from FILE]` | One inferred path to a project definition |
| `path ROOT SOURCE --to-effect KIND [--from FILE]` | One chain to matching effect evidence |
| `inspect ROOT NAME [--intent TASK] [--from FILE]` | [Symbol card](inspect.md) with task presets, explicit `--select` fields, `--owner` or `--line` for one of several declarations, and `--compare` with a saved card after an edit |
| `explain ROOT SYMBOL [--from FILE]` | Definition, resolved direct project callees, effects and property risks |
| `diagnostics ROOT` | Syntax diagnostics and separate partial-extraction locations |
| `dependency ROOT MODULE NAME [--from FILE] [--require]` | Trace an installed JS/TS export and its calls without scanning the project |
| `effects ROOT NAME [--from FILE]` | Direct and reachable sites with evidence and bounds |
| `purity`, `determinism`, `idempotence`, `transactions`, `invariants` followed by ROOT NAME | Focused text report. JSON includes all property assessments |
| `index ROOT`, `status ROOT`, `verify ROOT` | Reconcile files, show reuse and delta. Verify also rehashes unchanged files |
| `doctor ROOT`, `clean ROOT` | Show provider paths and budget, or remove that root's index and collect unreferenced blobs |
| `compact ROOT` | Reclaim free pages in the shared SQLite database for all roots |
| `serve`, `stop`, `mcp` | Foreground daemon, graceful shutdown, stdio bridge |

For TypeScript and TSX, Astlynx checks Tree-sitter recovery sites with Oxc. When Oxc accepts the file, the sites appear under `partial_extraction` in the diagnostics response. They indicate potentially missing graph facts. Use LSP diagnostics to check types.

For individual `callers`, `references`, `impact` and `effects` symbol queries, use [source context](context.md) to include the matching expression (`--context auto`) or a fixed number of lines on each side (`--context 0` through `--context 10`). MCP accepts `"context":"auto"` or an integer.

Use `--json` for machine output and `--limit N` for row queries (default 40, maximum 500). Parser coordinates are 1-based lines and **byte** columns. Names are exact and case sensitive. Homonyms, overloads, shadowing and dynamic dispatch require semantic checking.

## Agent format

Use `--format agent` for compact text grouped by relative path. The CLI keeps its usual output unless you request this view. For machine-readable data use `--json` on its own. MCP defaults to JSON and accepts `"format":"agent"`.

```sh
astlynx references "$root" persist --format agent
astlynx impact "$root" persist --format agent --max-tokens 1024
astlynx impact "$root" persist --format agent --expand 1 --context 1
astlynx route "$root" persist --task references --format agent --budget 2048
```

```json
{"op":"callers","root":"/absolute/path/to/checkout","name":"persist","format":"agent","expand":1}
```

For [native rename previews and apply](rename.md#compact-agent-view), agent output lists all edit sites and rejects budgets, limits and expansion. The following ranking and paging rules apply to searches.

The ranked view supports `references`, `definitions`, `callers`, `callees`, `impact`, `symbols`, `types`, `implementations`, `imports`, `diagnostics`, `find` and `route`. It excludes Git change reports. Existing file scope, context and verification rules still apply.

- The header gives the evidence, any shared name and the number shown over the page total. Each `#N line:column` keeps its original rank even when sorting paths changes display order. A repeated detail such as a signature appears as `=#N`, pointing to the displayed row that carries it.
- Repeat the query with the same scope and limit plus `--expand N` (MCP `expand`) for one row, including its detail and any resolved target. No token cap is required. Ranks can change after edits. An out-of-page rank shows zero rows.
- [Route](route.md) ranks primary hits first, then supplemental definitions and callers. Each section has its own limit of up to 500, so route accepts ranks through 1500. [Find](find.md) preserves definition, call and reference ranks through 1500 as well. A lexical `declaration?` is a hint. Check strategy, ambiguity and match labels before relying on any result.
- `partial N` counts parser extraction gaps on the original coverage page. `coverage_truncated` means more gaps exist than the page reports. `skipped N` counts skipped files. These project-wide warnings can appear even when every match fits. Agent output summarizes them so repeated paths and diagnostics leave room for source excerpts. If the reported gaps or skips include the file selected by `--from`, a separate warning identifies the affected scope. A `diagnostics` query still shows its primary diagnostic rows.
- `truncated` flags a search or page limit. Check `incomplete` and `scan_incomplete` separately. [Output budgets](token-budget.md) retain whole ranked rows and report their own truncation. A hidden LSP check sets `verification_omitted`. Very small caps may leave only an incomplete-evidence warning.

To inspect coverage, repeat the same query and scope with `--json` in place of `--format agent` (MCP `"format":"json"`). Remove `expand`, `budget` and `max_tokens`. Read `partial_extraction` for locations and reasons and `skipped` for paths. Keep the same `limit` to inspect the reported page. For more parser gaps, use `astlynx diagnostics "$root" --json --limit 500`.

Grouping saves the most space when many matches share paths or signatures. One hit can take more space than ordinary CLI text. To compare all three views on a local fixture, run `cargo test --locked --test e2e agent::compare_complete_cli_payloads -- --nocapture`. The test measures UTF-8 bytes including the final newline. It does not estimate model token use.

## Batch queries

Pass a JSON array or use `-` to read it from stdin. Output is always JSON.

```sh
astlynx batch "$root" '[{"op":"definitions","name":"persist"},{"op":"callers","name":"persist","limit":5}]'
echo '[{"op":"effects","name":"handle","file":"orders.ts"},{"op":"diagnostics"}]' | astlynx batch "$root" -
```

For MCP, use the same array in the `queries` argument.

```json
{"op":"batch","root":"/absolute/path/to/checkout","queries":[{"op":"definitions","name":"persist"},{"op":"callers","name":"persist"}]}
```

One refresh and one SQLite transaction cover the whole batch. Compare the top-level `generation` with `verify` to check the indexed project snapshot. External packages and concurrent filesystem writes are outside this guarantee. Each entry in `results` carries a zero-based `index`, `op`, and either `result` or `error`. Inspect every entry even when the command succeeds. Invalid envelopes, refresh failures and database errors fail the request. The top-level `skipped` list, when present, applies to all entries.

- Supply 1–32 queries, at most 128 KiB of array JSON. Successful result values share an 8 MiB serialized budget. Entries exceeding the remaining budget return an error.
- Use only `op`, `name`, `file` and `limit` in entries. Row limits range from 1 to 500. Effect traces keep their own [traversal bounds](architecture.md#evidence).
- Supported operations are inspect (up to eight per batch), symbols, definitions, references, types, implementations, imports, diagnostics, callers, callees, impact, effects and the five property queries. Nested batches, root overrides, provider calls, maintenance and edits return entry errors. Parser reads may populate internal index and trace caches.
- Top-level `timings_us.refresh` includes discovery, indexing and generation work. Its `scan` component measures file enumeration and metadata checks. Per-entry `row_sql` measures fact-row statements including row decoding. `resolution` covers the remaining query work, including validation, other SQL and package resolution. Timings exclude transport.

## Faster repeated reads

Add `--watch` to a parser read or batch, or set `"watch":true` in the outer MCP arguments. This opts **only that request** into snapshot reuse. Events may arrive late. Omit the option for immediate metadata checks after an edit. Run `astlynx verify "$root"` to rediscover files and rehash contents.

```sh
astlynx callers "$root" persist --watch --json
astlynx batch "$root" '[{"op":"symbols"},{"op":"imports"}]' --watch
```

On macOS and Linux, a clean watch can skip enumeration for up to five seconds from registration. The next request after expiry reconciles metadata even if notifications were missed. The JSON `refresh` field reports `scan` for ordinary batches, `watch-scan` for a new watch and scan, `watch-hit` for reuse or `fallback` when registration is unavailable. See [watch limits](architecture.md#request-and-snapshot).

## Compact effect reports

Effects, property and dependency queries share the same display options. Plain text shows up to eight effects and eight library definitions, with full chains for the displayed effects. Add a display option to see ranked examples with terminal locations. Plain `--json` and MCP calls without display options still return all collected evidence in the original format.

```sh
astlynx effects "$root" handle --summary --limit 2
astlynx effects "$root" handle --only db.write,event --depth 2 --exclude-tests --json
astlynx idempotence "$root" handle --summary --budget 2048
astlynx effects "$root" handle --expand 1
```

| CLI | MCP argument | Meaning |
|---|---|---|
| `--summary` | `summary: true` | Start with four examples per section. |
| `--limit N` | `limit` | Show up to 1–500 rows each for effects, libraries and skipped paths. Counts and property assessments are separate. |
| `--budget N` | `budget` | Cap successful output at 1,024–1,048,576 UTF-8 bytes. Includes the CLI newline. For MCP this bounds the decoded result text, excluding JSON-RPC framing. |
| `--depth N` | `depth` | Show effects up to 0–32 calls away. Direct sites have depth zero. |
| `--only KINDS` | `only` | Comma-separated exact effect kinds, including custom models. |
| `--confidence LABEL` | `confidence` | Match one evidence label exactly, including `proven`, `declared`, `inferred` or `unknown`. Proven syntax does not establish execution. |
| `--exclude-tests` | `exclude_tests: true` | Hide effects whose site or chain passes through a likely test path. This heuristic recognizes test and spec directories and common filenames such as `x.test.ts`, `test_x.py`, `x_test.rs` and `XTests.cs`. Inline test modules can still appear. |
| `--expand N` | `expand` | Select one effect by its 1-based rank (1–500) after filtering and before limiting, with its full representative chain. Repeat the same query and filters to inspect a displayed rank. |

MCP example arguments for the `astlynx` tool

```json
{"op":"effects","root":"/absolute/path/to/checkout","name":"handle","summary":true,"only":"db.write,event","exclude_tests":true,"limit":2,"budget":4096}
```

Property-specific risks rank first, followed by writes, network calls, events and other actionable sites. Shorter paths break ties. Filters affect displayed examples only. The traversal, cache and property assessments still cover the original query. **An empty view cannot establish safety.**

Compact JSON keeps `truncated` for traversal limits. In `summary`, `total` and `unknown` count collected effects before filtering. `omitted` includes the `filtered` subset and all other hidden effects. `unknown_omitted` counts hidden unknowns. Check `skipped`, `partial_libraries`, `libraries_omitted` and `library_calls_omitted` for missing context. Compact library rows omit snippets. A byte budget drops whole rows, prioritizing effects, and sets `summary.budget_truncated`. If even the metadata exceeds the budget, the fallback retains counts, risk names, possible conflicts and the analysis warning. Remove display options for the full JSON.

## Review Git changes

Run these in a Git checkout with the base commit available locally.

```sh
root=$(git rev-parse --show-toplevel)
astlynx diff "$root" --base origin/main --json
astlynx review "$root" --base origin/main
astlynx impact "$root" --changed --base origin/main
astlynx effects "$root" --changed --base origin/main
astlynx tests "$root" --changed --base origin/main
```

The default base is `HEAD`. Astlynx resolves the supplied revision once and compares that commit directly with files on disk. This includes committed, staged, unstaged and visible untracked changes. A working edit that undoes a staged change cancels it in the report. Git identifies staged moves and Astlynx pairs exact unstaged moves by content. Other moves can appear as a deletion and an addition.

MCP uses the same arguments without CLI flags. Omit `name` and `file` for these queries.

```json
{"op":"diff","base":"origin/main","root":"/absolute/path/to/checkout"}
```

```json
{"op":"tests","changed":true,"base":"origin/main","root":"/absolute/path/to/checkout"}
```

- `base_commit` identifies the snapshot. `files` lists source paths and previous paths for moves. `symbols` compares declaration text within a file by name, enclosing name and occurrence. Line shifts alone leave a symbol unchanged. Enclosing classes and functions can change along with a nested declaration.
- Each symbol includes `before` and `after` locations, direct call spellings in `added_calls` and `removed_calls`, and reachable project effect kinds in `added_effects` and `removed_effects`. Repeated sites count separately. The synthetic `<module>` covers top-level call, import and effect facts.
- `incomplete_effects` lists the sides (`before`, `after`) where a symbol's trace encountered unknowns, cycles or traversal limits. For example, replacing `db.insert()` with an unresolved `provider.save()` removes the detected `db.write` label. The new call may still write to the database.
- `callers` includes transitive candidates from both graphs, preferring current locations for identical sites. `tests` suggests existing files and callers using test directories, filenames and function names such as `test_save`. Test suggestions also follow unqualified calls with one eligible declaration in the language family. These weaker links do not extend the reported impact chain. Confirm with your test runner. These queries never run tests, install packages, check out revisions or invoke project clean filters.
- Inspect `unknown`, `skipped` and `truncated` before drawing conclusions. External imports, dynamic calls, parse gaps and ambiguous declarations can hide effects. `--limit` bounds returned sections. Analysis covers up to 256 changed files, 4096 facts per kind per changed file and the usual effect traversal limits. Review counts refer to the displayed results.

The comparison covers regular indexed sources in SHA-1 Git repositories. Git blobs are compared with raw working bytes, so checkout conversions such as CRLF can appear as edits. Configuration alone, unsupported languages and ignored untracked files are outside the source diff. The base graph uses a temporary SQLite savepoint and shares unchanged source facts with the current index.

## Disambiguate a symbol

When a name has multiple definitions, use the path from the results to select a source file. The same option works for property queries. MCP accepts the `file` argument. For a dependency query this argument names the importer.

```sh
astlynx definitions "$root" randomChance
astlynx effects "$root" randomChance --from src/vs/base/common/numbers.ts --json
```

Local JS/TS imports can resolve a runtime `.js` specifier to a TypeScript file. Competing source files or multiple declarations in the selected file can still leave an unknown result. A file scope selects the starting definition. It does not confine transitive calls to that file.

## Reading call edges

```sh
astlynx callers "$root" execute --from src/lib.rs --limit 5
astlynx callees "$root" execute --from src/lib.rs --json
astlynx impact "$root" refresh --from src/index.rs --limit 15
astlynx impact "$root" refresh --from src/index.rs --depth 2 --scope src/ --json
```

For symbol impact, `--depth N` stops traversal after 1–32 hops. Direct callers have depth 1. At depth 2 you also see callers of those callers. Omitting the flag keeps the usual traversal and page limits. The requested depth alone does not set `truncated`.

Use `--scope DIR` to restrict caller sites at **every hop**, before the scan and result limits. A caller outside the directory cannot bridge to a caller inside it. The starting definition selected by `--from` can be outside the directory. Binding still considers declarations across the project. Supply an existing project-relative directory with optional trailing slash. Absolute paths, parent components and symlinks are rejected.

Either flag adds `depth` and `parent` to impact rows. A direct site's parent is `null` (shown as `root` in text). Otherwise the parent is the one-based row number of the call site that led to this one, using the original page for `--expand`. Breadth-first traversal expands each caller declaration once, so multiple routes share the first shortest route. Omitting both flags preserves the original response shape. These options apply to symbol impact only and cannot be combined with `--changed`.

MCP accepts the same options on the `astlynx` tool. For example, send the following arguments.

```json
{"op":"impact","root":"/absolute/path/to/checkout","name":"refresh","file":"src/index.rs","depth":2,"scope":"src/","limit":15}
```

Each call site has a `match` label. Stronger syntax matches come first and include a `target` declaration with its path, owner and position. Only three labels drive transitive impact.

- `import` follows a resolved local import.
- `local` selects a unique same-file declaration for an unqualified call.
- `receiver` matches a containing class, an explicit type, a Rust impl receiver or a module qualifier. JavaScript and TypeScript arrows inside a class method inherit its `this` binding. The call site retains the named callback as its owner. Ordinary nested functions have their own `this`.

A bare call with one eligible declaration elsewhere in the language family is marked `unique`. Other spelling candidates use `name`. Both remain visible for direct searches and stop traversal. With no indexed definition and no file scope, spelling searches cover all families. Callees also show `unresolved-import` sites. Dynamic dispatch, shadowing and inferred variable types can leave calls ambiguous. The graph inspects up to 4,096 facts per lookup and 32,768 per query, setting `truncated` when a scan or daemon page limit cuts results short. For [token-limited output](token-budget.md), check `summary.budget_truncated` separately. A warning-only result reports `truncated_by` at the top level.

Use `--verify-lsp` (MCP `"verify_lsp":true`) to request a definition for the first `name` candidate on the returned page. Optional `--provider` selects a configured server. The site's `verification` contains the provider result with zero-based UTF-16 ranges or an availability report. This runs after traversal and leaves the syntax ranking unchanged. By default these queries start no language server.

## Cross-check navigation against source text

```sh
astlynx callers "$root" save --cross-check --limit 10
astlynx references "$root" save --cross-check --context 1 --max-tokens 2048 --json
astlynx impact "$root" save --from src/store.ts --cross-check --verify-lsp
```

For MCP, pass the same options to the `astlynx` tool.

```json
{"root":"/absolute/project","op":"callers","name":"save","cross_check":true,"budget":4096}
```

The check compares one graph page with exact, case-sensitive spellings in indexed source files. It accepts identifiers of 1–180 letters, digits, underscores or dollar signs. The same characters define word boundaries. Use a named query without `--changed`. By default the check is off.

- Each item's `text_match` is `exact` at the identifier, `unmatched` in a scanned file (for example an alias), `unchecked` when the scan could not decide, or `other_symbol` for a different name in transitive impact. The original graph coordinates and order stay intact.
- `cross_check.ambiguous` counts name-only calls or references with multiple indexed definitions of that spelling. Ambiguity can overlap an exact text match. `indexed_definitions` counts up to 500 declarations across the project, even with `--from`. Zero means no indexed declaration was found.
- `possible_misses` lists up to 12 text locations outside the page and known declaration positions, also capped by `--limit`. A `call_hint` means the next non-whitespace character is `(`. Inspect these candidates for comments, strings, imports, homonyms, out-of-scope uses and rows beyond the graph limit. The count and `samples_omitted` are under `cross_check`. Locations use one-based lines and UTF-8 byte columns.
- The scan prioritizes page files, checks source hashes and stops at 512 files, 16 MiB total or 4,096 hits. The index excludes unsupported files and skips invalid UTF-8 or sources over 2 MiB. Check `cross_check.warnings` for scan limits, unavailable sources, skipped files, partial extraction, diagnostics, a reused watch snapshot or truncated results. Known gaps set `incomplete`. Completeness always remains unknown. Aliases and dynamic calls may have no exact spelling.
- Counts describe the page before output budgets or expansion. Smaller budgets can omit items, samples, verification details or even the report. Check `summary` and truncation notices.

Only `--verify-lsp` (MCP `verify_lsp: true`) allows the check to start an external provider. It requests a definition for at most one ambiguous site with an exact spelling. Optional `--provider` selects a configured server and requires that opt-in. The `lsp` status distinguishes `not_requested`, `no_eligible_site`, `unavailable`, `empty` and `response`. Inspect the item's raw `verification` to see which location the provider returned. A response can point elsewhere. Graph evidence stays inferred.

## Trace a call or effect

Use the disposable project above to inspect a single route or summarize the starting function.

```sh
astlynx path "$root" handle persist
astlynx path "$root" handle --to-effect db.write --from orders.ts --json
astlynx explain "$root" submit
```

The first query follows `handle` → `submit` → `persist`. Each resolved project step records the call location, the expression in `via` and the destination in `definition`. The effect query continues to `db.insert` and reports the site's evidence and reason. A contract can supply evidence at a definition without a call. A path from a symbol to itself has zero steps.

A `found` result shows one representative chain. Execution remains unverified. A `no_known_path` result has unknown evidence and cannot establish absence. Check `boundaries` for ambiguity, dynamic dispatch, missing imports and cycles. Use `--from` to select the starting file. The walk follows the same import and spelling rules as `effects`, including installed packages for effect searches. Symbol targets use the definition name, even for an aliased import.

`incomplete` flags known gaps such as skipped files, cycles or unknown calls, even when a path was found. The walk expands at most 256 project definitions through 32 call levels and sets `truncated` on traversal limits. `--limit` caps displayed and JSON rows per section (boundaries for path, callees and effects for explain). `output_limited` indicates omitted rows. The selected path stays intact.

MCP accepts these arguments. The default response contains JSON. Add `"format":"text"` for the CLI rendering.

```json
{"op":"path","root":"/absolute/path/to/checkout","name":"handle","target":"persist"}
```
```json
{"op":"path","root":"/absolute/path/to/checkout","name":"handle","to_effect":"db.write","file":"orders.ts"}
```
```json
{"op":"explain","root":"/absolute/path/to/checkout","name":"submit","format":"text"}
```

## Storage and upgrades

The daemon stores its index and settings in `~/.astlynx` by default. To isolate a session, set `ASTLYNX_HOME` to a private absolute directory outside the source tree. After upgrading the binary or changing the server PATH, run `astlynx stop` once. The next query starts the new daemon.

Run `astlynx compact "$root"` during a quiet period to reclaim space after migration or cleanup. It rewrites the **entire shared database**, can block other writers and needs temporary disk space. The reported byte counts cover SQLite pages. A busy checkpoint can leave WAL space allocated. Normal use reuses free pages automatically.

## Inspect installed packages

Run these in a checkout with the package already installed. Use the actual importing file in a monorepo to select the right package version.

```sh
astlynx dependency "$PWD" @tanstack/react-query useQuery
astlynx dependency "$PWD" @tanstack/react-query useQuery --from src/client.ts --json
astlynx effects "$PWD" loadOrders --json
```

The same MCP tool accepts these arguments in a `tools/call` request.

```json
{"op":"dependency","root":"/absolute/path/to/checkout","module":"@tanstack/react-query","name":"useQuery","file":"src/client.ts"}
```

Use `default` for a default export and `--require` (MCP `"require":true`) for CommonJS resolution. The result includes `libraries` with package versions, installed definitions, short excerpts and optional original source locations, `library_calls` with call sites, `effects` with representative chains, and `library_cache` counters. Text output defaults to eight rows per library and effect section. Use `--limit` to adjust the display or `--json` for all collected evidence.

Effect and property queries follow static named and default imports automatically. Ordinary project symbol searches skip `node_modules`. Astlynx never installs or executes packages for these queries. Missing packages, unsupported exports and dynamic calls can leave effects unknown. See [resolution rules and limits](architecture.md#installed-packages).

## Optional semantic queries

For reproducible server installation see [the provider guide](architecture.md#providers). Run these commands on a trusted workspace. A language server may execute project tools or fetch dependencies. The parser has no remote analysis service or telemetry.

```sh
astlynx doctor "$root"
astlynx lsp "$root" orders.ts 2 21 definition
astlynx lsp "$root" orders.ts 1 11 references
astlynx lsp "$root" orders.ts 1 1 diagnostics
astlynx rename "$root" persist store --preview --from orders.ts --json
# Alternatively, start from a known position.
astlynx rename "$root" orders.ts 1 11 store --json
# Review the complete WorkspaceEdit before choosing to write.
# astlynx rename "$root" --apply TOKEN_FROM_PREVIEW
```

Inputs use 1-based line and UTF-16 column. Raw LSP ranges are zero-based UTF-16. Methods include definition, references, implementation, typeDefinition, hover, documentSymbol and diagnostics. Pass `--provider COMMAND` to select a configured provider. Server availability and capabilities vary. A structured `unavailable` response is distinct from an empty result.

For an optional [hybrid review](rename.md#hybrid-review), add `--hybrid` to symbol and explicit previews. Use `decline ROOT --hybrid` to revoke the current plan. MCP accepts `hybrid: true` for `rename`, `edit` and `decline`.

See [reviewing a rename](rename.md) for unique definition lookup, grouped previews and automatic verification. The existing `apply ROOT TOKEN` command accepts the same token. Rename checks prepareRename when advertised, limits edits to ordinary indexed files and checks hashes again at apply time. Use a recoverable working tree. Each replacement is atomic per file. A crash or competing writer can leave a partial multi-file change. Review diffs and run project checks. No parser-based write fallback is provided.

### Reusing a language server

For several queries in the same trusted checkout, pass `--reuse-lsp` on **each** request or set MCP `"reuse_lsp": true`. For example, look up references and preview a rename with the same provider.

```sh
astlynx lsp "$root" orders.ts 1 11 references --reuse-lsp --json
astlynx rename "$root" persist store --preview --from orders.ts --reuse-lsp --json
```

The optional flag also works alongside `--verify-lsp`. It never enables verification by itself or authorizes writes. Successful opted-in LSP responses include `lsp_reused`, including in a preview or a site's verification. Each request asks the provider for a fresh result. Diagnostics always start cold to collect new publications.

The daemon keeps at most one server for up to 30 seconds idle and five minutes overall. Changing the root, provider, options or workspace files can trigger a cold start. Omit the flag for a fresh worker, especially after external dependency changes or on filesystems with unreliable timestamps. See [freshness limits](architecture.md#language-server-sessions). Run `astlynx stop` to release the server immediately.

## MCP

Point a stdio client at the absolute executable with argument `mcp`. Example Codex configuration, shown for manual use only:

```toml
[mcp_servers.astlynx]
command = "/absolute/path/to/astlynx"
args = ["mcp"]
```

Claude Code project configuration:

```json
{"mcpServers":{"astlynx":{"command":"/absolute/path/to/astlynx","args":["mcp"]}}}
```

In T3 Code, add the same stdio command and argument through its MCP server management interface for the desired agent. Clients using the same account and data directory share the daemon. The single tool is named `astlynx`. Example tools/call after initialize:

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"astlynx","arguments":{"op":"effects","root":"/absolute/path/to/checkout","name":"handle"}}}
```

Use an absolute root in every tool call. Use unique JSON keys and keep each MCP request within 1 MiB including the newline. For an [explicit edit preview](edits.md), use `op` set to `edit` and supply the `edits` array. For LSP add `file`, `line`, `column`, `method` and optionally `provider`. For a rename preview use `new_name` with either `name` and optional declaration `file`, or `file`, `line` and `column`. Review all sites and warnings. Only after approval, send `op: "apply"` with the same `root` and returned `token`. A successful `outcome: "verified"` confirms the approved bytes across all changed files. A preview token is a freshness check, not an authorization boundary. Give filesystem access only to trusted clients.
