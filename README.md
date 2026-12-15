# Semledger

Ask where a function is called, what it may change, and why. Semledger is a local Rust library, CLI and stdio MCP server for macOS and Linux. Multiple clients share a Unix socket and SQLite index. Every query names its own project or Git worktree.

TypeScript, TSX, JavaScript, JSX, Rust, C# and Python work without a language server. Optional LSP requests resolve a position using a real compiler or type checker. The parser is deliberately conservative about effects. No matching effects means **unknown**.

## Install from source

Install Git, [rustup](https://rustup.rs/) and a C toolchain (Xcode Command Line Tools on macOS, build-essential on Debian/Ubuntu). SQLite is bundled.

```sh
rustup toolchain install 1.91.0 --profile minimal
cargo install --path . --locked
semledger --help
```

For development use `cargo build --release --locked` and `target/release/semledger`. After changing the binary, server PATH or environment, run `semledger stop` once. The next query starts a fresh daemon.

## Try it in a disposable project

```sh
root=$(mktemp -d)
cat > "$root/orders.ts" <<'TS'
function persist() { db.insert(42) }
function submit() { persist(); bus.emit("created") }
function handle() { submit() }
TS
semledger index "$root"
semledger definitions "$root" persist
semledger impact "$root" persist
semledger effects "$root" handle
semledger idempotence "$root" handle --json
semledger status "$root"
```

The trace links handle on line 3 to submit on line 2 and persist on line 1. The database write alone leaves repeat safety open. Emitting another event on retry is a separate risk. Edit the file in another process and repeat the query. A metadata scan happens on each parser request.

| Command after `semledger` | Result |
|---|---|
| `symbols ROOT [NAME]`, `definitions ROOT NAME`, `references ROOT NAME` | Declaration and identifier candidates |
| `imports ROOT`, `types ROOT [NAME]`, `implementations ROOT [NAME]` | Import statements, explicit annotations and inheritance candidates |
| `callers ROOT NAME`, `callees ROOT NAME`, `impact ROOT NAME` | Incoming, outgoing and transitive incoming call sites |
| `diagnostics ROOT` | Syntax diagnostics and separate partial-extraction locations |
| `dependency ROOT MODULE NAME [--from FILE] [--require]` | Trace an installed JS/TS export and its calls without scanning the project |
| `effects ROOT NAME` | Direct and reachable sites with evidence and bounds |
| `purity`, `determinism`, `idempotence`, `transactions`, `invariants` followed by ROOT NAME | Focused text report. JSON includes all property assessments |
| `index ROOT`, `status ROOT`, `verify ROOT` | Reconcile files, show reuse and delta. Verify also rehashes unchanged files |
| `doctor ROOT`, `clean ROOT` | Show provider paths and budget, or remove that root's index and collect unreferenced blobs |
| `serve`, `stop`, `mcp` | Foreground daemon, graceful shutdown, stdio bridge |

For TypeScript and TSX, Semledger checks Tree-sitter recovery sites with Oxc. When Oxc accepts the file, the sites appear under `partial_extraction` in the diagnostics response. They indicate potentially missing graph facts. Use LSP diagnostics to check types.

Use `--json` for machine output and `--limit N` for row queries (default 40, maximum 500). Parser coordinates are 1-based lines and **byte** columns. Names are exact and case sensitive. Homonyms, overloads, shadowing and dynamic dispatch require semantic checking.

## Inspect installed packages

Run these in a checkout with the package already installed. Use the actual importing file in a monorepo to select the right package version.

```sh
semledger dependency "$PWD" @tanstack/react-query useQuery
semledger dependency "$PWD" @tanstack/react-query useQuery --from src/client.ts --json
semledger effects "$PWD" loadOrders --json
```

The same MCP tool accepts these arguments in a `tools/call` request.

```json
{"op":"dependency","root":"/absolute/path/to/checkout","module":"@tanstack/react-query","name":"useQuery","file":"src/client.ts"}
```

Use `default` for a default export and `--require` (MCP `"require":true`) for CommonJS resolution. The result includes `libraries` with package versions, installed definitions, short excerpts and optional original source locations, `library_calls` with call sites, `effects` with representative chains, and `library_cache` counters. Text output defaults to eight rows per library and effect section. Use `--limit` to adjust the display or `--json` for all collected evidence.

Effect and property queries follow static named and default imports automatically. Ordinary project symbol searches skip `node_modules`. Semledger never installs or executes packages for these queries. Missing packages, unsupported exports and dynamic calls can leave effects unknown. See [resolution rules and limits](docs/architecture.md#installed-packages).

## Optional semantic queries

For reproducible server installation see [the provider guide](docs/architecture.md#providers). Run these commands on a trusted workspace. A language server may execute project tools or fetch dependencies. The parser has no remote analysis service or telemetry.

```sh
semledger doctor "$root"
semledger lsp "$root" orders.ts 2 21 definition
semledger lsp "$root" orders.ts 1 11 references
semledger lsp "$root" orders.ts 1 1 diagnostics
semledger rename "$root" orders.ts 1 11 store --json
# Review the complete WorkspaceEdit before choosing to write.
# semledger apply "$root" TOKEN_FROM_PREVIEW
```

Inputs use 1-based line and UTF-16 column. Raw LSP ranges are zero-based UTF-16. Methods include definition, references, implementation, typeDefinition, hover, documentSymbol and diagnostics. Pass `--provider COMMAND` to select an installed registry entry. Server availability and capabilities vary. A structured `unavailable` response is distinct from an empty result.

Rename checks prepareRename when advertised, limits edits to ordinary indexed files and checks hashes again at apply time. Use a recoverable working tree. Each replacement is atomic per file. A crash or competing writer can leave a partial multi-file change. Review diffs and run project checks. No parser-based write fallback is provided.

## MCP

Point a stdio client at the absolute executable with argument `mcp`. Example Codex configuration, shown for manual use only:

```toml
[mcp_servers.semledger]
command = "/absolute/path/to/semledger"
args = ["mcp"]
```

Claude Code project configuration:

```json
{"mcpServers":{"semledger":{"command":"/absolute/path/to/semledger","args":["mcp"]}}}
```

In T3 Code, add the same stdio command and argument through its MCP server management interface for the desired agent. Clients using the same account and data directory share the daemon. The single tool is named `semledger`. Example tools/call after initialize:

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"semledger","arguments":{"op":"effects","root":"/absolute/path/to/checkout","name":"handle"}}}
```

Use an absolute root in every tool call. For LSP add `file`, `line`, `column`, `method` and optionally `provider`. For rename use `new_name`. Only `apply` with the returned `token` writes source. A preview token is a freshness check, not an authorization boundary. Give filesystem access only to trusted clients.

## Development

```sh
rustup component add rustfmt clippy
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
python3 scripts/live.py
FILES=5000 python3 scripts/bench.py
```

See [design and extensions](docs/architecture.md), [source survey](docs/research.md), [measurements](docs/benchmarks.md) and [acceptance evidence](docs/acceptance.md). The project is distributed under [MIT](LICENSE). Third-party crates retain their own licenses. External language servers are installed separately.
