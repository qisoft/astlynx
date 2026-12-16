# Astlynx

Ask where a function is called, what it may change, and why. Astlynx is a local Rust library, CLI and stdio MCP server for macOS and Linux. Multiple clients share a Unix socket and SQLite index. Every query names its own project or Git worktree.

TypeScript, TSX, JavaScript, JSX, Rust, C# and Python work without a language server. Optional LSP requests resolve a position using a real compiler or type checker. The parser is deliberately conservative about effects. No matching effects means **unknown**.

## Registry installation

For a published release, choose one installation method. The npm package includes native macOS and Linux (glibc) binaries for x64 and arm64. It requires Node.js 24+ and runs without an install script. Cargo builds from source using the prerequisites below.

```sh
npm install --global astlynx
# or
cargo install astlynx --locked
```

## Install from source

Install Git, [rustup](https://rustup.rs/), CMake and a C/C++ toolchain (Xcode Command Line Tools on macOS, build-essential on Debian/Ubuntu). SQLite is bundled.

```sh
git clone https://github.com/qisoft/astlynx.git
cd astlynx
rustup toolchain install 1.91.0 --profile minimal
cargo install --path . --locked
astlynx --help
```

For development use `cargo build --release --locked` and `target/release/astlynx`. After changing the binary, server PATH or environment, run `astlynx stop` once. The next query starts a fresh daemon.

## Versioning

Astlynx uses one stable SemVer number in Cargo.toml, Cargo.lock and the root package.json. Run `astlynx --version` to see the CLI version. MCP reports the same build version during initialization. Language packages, including the Go example, have their own versions.

After the checks pass on a push to main, GitHub Actions commits the updated manifests together. Count one bump per first-parent commit in chronological order. A squash or merge counts once. For GitHub merge commits, use a Conventional Commit PR title.

| Commit | Change from 1.2.3 |
| --- | --- |
| `feat(cli): add a command` | 1.3.0 |
| `fix!: remove a flag` or a `BREAKING CHANGE:` footer | 2.0.0 |
| Any other commit, including docs and plain messages | 1.2.4 |

Breaking changes also advance the major version before 1.0. Counting starts with the commit that introduces scripts/version.py. The latest successful main run catches up on pending commits. Older runs skip superseded heads. The bot uses a normal push with the repository token and requires permission to write main. A rejected push leaves main unchanged. Rerun the latest checks after fixing permissions. The bot's release commit marks the last processed change. Keep main history intact and pull before pushing more changes.

Use Python 3.11+ and a full checkout. Run `python3 scripts/version.py check` to verify consistency, `python3 scripts/version.py plan` to preview the next version and `python3 scripts/test_version.py` to exercise the planner. Leave version edits to CI. After the version commit, [Publish Astlynx](.github/workflows/publish.yml) builds and publishes the matching CLI and crate. See [release setup and recovery](docs/releases.md).

## Add a language

All five default languages are [packages](languages) loaded through the same interface as third-party extensions. The [Go example](examples/go) ships as source outside the default set. From this checkout run the following commands.

```sh
astlynx language check ./examples/go
astlynx install ./examples/go
astlynx language list
astlynx definitions /absolute/path/to/go/project Clock
astlynx language remove go
```

Install trusted packages directly by name with `astlynx install npm:@scope/package@1.2.3` or `astlynx install crate:package@1.2.3` (illustrative names). Astlynx has no package catalog. The package supplies its language ID, extensions, grammar, rules and optional server settings. Local directories, npm tarballs and Cargo archives also work offline. The daemon picks up changes on the next request. Read [the package guide](docs/languages.md) before installing or authoring a module.

## Upgrade from Semledger

Stop the previous daemon with `semledger stop` before switching binaries. Update MCP clients to run `astlynx mcp` and call the `astlynx` tool. No data migration is required.

Astlynx uses the first available location in this order: `ASTLYNX_HOME`, `SEMLEDGER_HOME`, an existing `~/.astlynx`, then an existing `~/.semledger`. New installations create `~/.astlynx`. Existing indexes, provider settings and previews stay in place. The first indexed query upgrades old fact tables in a transaction and clears cached effect answers. Allow temporary disk space for the rewrite. Use a separate data directory for older binaries after upgrading. If both directories exist, select the desired one with `ASTLYNX_HOME`. Directories are never merged.

Project configuration in `.astlynx.json` takes precedence over `.semledger.json`. The previous `SEMLEDGER_MIB` and `SEMLEDGER_WORKERS` settings still work when their `ASTLYNX_*` equivalents are unset.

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

The trace links handle on line 3 to submit on line 2 and persist on line 1. The database write alone leaves repeat safety open. Emitting another event on retry is a separate risk. Edit the file in another process and repeat the query. A metadata scan happens on each parser request.

| Command after `astlynx` | Result |
|---|---|
| `symbols ROOT [NAME]`, `definitions ROOT NAME`, `references ROOT NAME` | Declaration and identifier candidates |
| `imports ROOT`, `types ROOT [NAME]`, `implementations ROOT [NAME]` | Import statements, explicit annotations and inheritance candidates |
| `callers ROOT NAME`, `callees ROOT NAME`, `impact ROOT NAME` | Incoming, outgoing and transitive incoming call sites |
| `diagnostics ROOT` | Syntax diagnostics and separate partial-extraction locations |
| `dependency ROOT MODULE NAME [--from FILE] [--require]` | Trace an installed JS/TS export and its calls without scanning the project |
| `effects ROOT NAME [--from FILE]` | Direct and reachable sites with evidence and bounds |
| `purity`, `determinism`, `idempotence`, `transactions`, `invariants` followed by ROOT NAME | Focused text report. JSON includes all property assessments |
| `index ROOT`, `status ROOT`, `verify ROOT` | Reconcile files, show reuse and delta. Verify also rehashes unchanged files |
| `doctor ROOT`, `clean ROOT` | Show provider paths and budget, or remove that root's index and collect unreferenced blobs |
| `compact ROOT` | Reclaim free pages in the shared SQLite database for all roots |
| `serve`, `stop`, `mcp` | Foreground daemon, graceful shutdown, stdio bridge |

For TypeScript and TSX, Astlynx checks Tree-sitter recovery sites with Oxc. When Oxc accepts the file, the sites appear under `partial_extraction` in the diagnostics response. They indicate potentially missing graph facts. Use LSP diagnostics to check types.

Use `--json` for machine output and `--limit N` for row queries (default 40, maximum 500). Parser coordinates are 1-based lines and **byte** columns. Names are exact and case sensitive. Homonyms, overloads, shadowing and dynamic dispatch require semantic checking.

## Disambiguate a symbol

When a name has multiple definitions, use the path from the results to select a source file. The same option works for property queries. MCP accepts the `file` argument. For a dependency query this argument names the importer.

```sh
astlynx definitions "$root" randomChance
astlynx effects "$root" randomChance --from src/vs/base/common/numbers.ts --json
```

Local JS/TS imports can resolve a runtime `.js` specifier to a TypeScript file. Competing source files or multiple declarations in the selected file can still leave an unknown result. A file scope selects the starting definition. It does not confine transitive calls to that file.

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

Effect and property queries follow static named and default imports automatically. Ordinary project symbol searches skip `node_modules`. Astlynx never installs or executes packages for these queries. Missing packages, unsupported exports and dynamic calls can leave effects unknown. See [resolution rules and limits](docs/architecture.md#installed-packages).

## Optional semantic queries

For reproducible server installation see [the provider guide](docs/architecture.md#providers). Run these commands on a trusted workspace. A language server may execute project tools or fetch dependencies. The parser has no remote analysis service or telemetry.

```sh
astlynx doctor "$root"
astlynx lsp "$root" orders.ts 2 21 definition
astlynx lsp "$root" orders.ts 1 11 references
astlynx lsp "$root" orders.ts 1 1 diagnostics
astlynx rename "$root" orders.ts 1 11 store --json
# Review the complete WorkspaceEdit before choosing to write.
# astlynx apply "$root" TOKEN_FROM_PREVIEW
```

Inputs use 1-based line and UTF-16 column. Raw LSP ranges are zero-based UTF-16. Methods include definition, references, implementation, typeDefinition, hover, documentSymbol and diagnostics. Pass `--provider COMMAND` to select a configured provider. Server availability and capabilities vary. A structured `unavailable` response is distinct from an empty result.

Rename checks prepareRename when advertised, limits edits to ordinary indexed files and checks hashes again at apply time. Use a recoverable working tree. Each replacement is atomic per file. A crash or competing writer can leave a partial multi-file change. Review diffs and run project checks. No parser-based write fallback is provided.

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

See [design and extensions](docs/architecture.md), [source survey](docs/research.md), [measurements](docs/benchmarks.md), [five-repository validation](docs/oss-validation.md) and [acceptance evidence](docs/acceptance.md). The project is distributed under [MIT](LICENSE). Third-party crates retain their own licenses. External language servers are installed separately.
