<div align="center">

<h1><img src="docs/assets/astlynx.svg" alt="Astlynx" width="100%"></h1>

**Local code intelligence for coding agents working across Git worktrees.**

[![CI](https://github.com/qisoft/astlynx/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/qisoft/astlynx/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/astlynx?color=cb3837&logo=npm)](https://www.npmjs.com/package/astlynx)
[![crates.io](https://img.shields.io/crates/v/astlynx?color=e89555&logo=rust)](https://crates.io/crates/astlynx)
[![License](https://img.shields.io/badge/license-MIT-36b99b)](LICENSE)

[Install](#install) · [Quickstart](#quickstart) · [MCP](#connect-your-agent) · [CLI reference](docs/cli.md) · [Language packages](docs/languages.md) · [Benchmarks](docs/benchmarks.md)

</div>

Astlynx traces a function through your codebase and shows where it can write to a database, send an event or call an external service. Each step points to a file and line you can inspect.

One local daemon serves the CLI and MCP clients. Agents working on different branches share the index for identical files. Each query sees the files and uncommitted changes in its own worktree.

## Install

Choose one command on macOS or Linux.

```sh
npm install -g astlynx
```

```sh
cargo install astlynx --locked
```

The npm package ships native binaries for x64 and arm64. It requires Node.js 24+ on both platforms and glibc on Linux. Cargo builds from source with Rust, CMake and a C/C++ toolchain. Run `astlynx --version` to check the installation.

**Built in** · TypeScript and TSX · JavaScript and JSX · Rust · C# · Python

## Quickstart

**What happens if we retry a checkout?** Try this in a temporary directory. No database, event broker or language server is needed.

```sh
root=$(mktemp -d)
cat > "$root/orders.ts" <<'TS'
function saveOrder() { db.insert(42) }
function checkout() { saveOrder(); bus.emit("order.created") }
function retry() { checkout() }
TS

astlynx effects "$root" retry
```

The first query starts the daemon and indexes the directory. Here are the two paths it finds, condensed for readability.

```text
retry                                      orders.ts:3
└── checkout                               orders.ts:2
    ├── saveOrder → db.insert   db.write   orders.ts:1
    └── bus.emit                event      orders.ts:2
```

A retry could emit a second `order.created` event. Whether the insert creates a duplicate depends on the database and application logic. Follow up with a narrower question.

```sh
astlynx idempotence "$root" retry
astlynx impact "$root" saveOrder
astlynx path "$root" retry saveOrder
astlynx path "$root" retry --to-effect db.write
astlynx explain "$root" checkout
astlynx effects "$root" checkout --from orders.ts --json
```

Edit the file and run the same query again. Astlynx checks for changes automatically.

> [!NOTE]
> Call chains describe possible execution paths. **No detected effects means unknown.** Check the source before relying on a result, especially with overloads, dynamic dispatch or missing dependencies. [How evidence works](docs/architecture.md#evidence)

## Explore a repository

Run these commands from the worktree you want to inspect. Substitute a symbol and file from your project.

```sh
root="$(git rev-parse --show-toplevel)"
```

| Question | Command |
| --- | --- |
| What could happen on retry? | [`astlynx inspect "$root" checkout --intent retry`](docs/inspect.md) |
| What does it depend on and what can it change? | `astlynx inspect "$root" checkout --select dependencies,mutations` |
| What did my edit change? | [`astlynx inspect "$root" --compare "$handle"`](docs/inspect.md#limits-and-follow-ups) |
| Where is this defined? | `astlynx definitions "$root" checkout` |
| Who calls it directly? | `astlynx callers "$root" checkout` |
| What does it call? | `astlynx callees "$root" checkout` |
| What changed since the base commit? | [`astlynx diff "$root" --base origin/main`](docs/cli.md#review-git-changes) |
| Which callers could a change affect? | `astlynx impact "$root" checkout --limit 15` |
| Where can it perform I/O? | `astlynx effects "$root" checkout --from src/orders.ts` |
| Does it read the clock or use randomness? | `astlynx determinism "$root" checkout` |
| How can I preview a symbol rename? | [`astlynx rename "$root" checkout placeOrder --preview --from src/orders.ts`](docs/rename.md) |
| How many files were reused? | `astlynx status "$root"` |

### Follow a call into `node_modules`

Ordinary searches skip dependencies. To inspect an installed JavaScript or TypeScript export, pass the actual importer so Astlynx can resolve the right version in a monorepo.

```sh
astlynx dependency "$root" @tanstack/react-query useQuery --from src/client.ts --json
```

Astlynx reads the relevant package files on demand without installing or running the dependency. [Resolution rules and limits](docs/architecture.md#installed-packages)

## Connect your agent

Run `command -v astlynx` and use the resulting absolute path in your MCP client. All clients can share the same daemon.

<details>
<summary><strong>Codex</strong> · <code>~/.codex/config.toml</code></summary>

```toml
[mcp_servers.astlynx]
command = "/absolute/path/to/astlynx"
args = ["mcp"]
```

</details>

<details>
<summary><strong>Claude Code</strong> · project <code>.mcp.json</code></summary>

```json
{
  "mcpServers": {
    "astlynx": {
      "command": "/absolute/path/to/astlynx",
      "args": ["mcp"]
    }
  }
}
```

</details>

<details>
<summary><strong>T3 Code and other stdio clients</strong></summary>

Add an MCP server named `astlynx` in the agent's settings. Select stdio, set the command to the absolute executable path and pass `mcp` as its only argument.

</details>

The server exposes one tool, `astlynx`. Every call includes the absolute checkout root, so concurrent agents can query different worktrees without switching global state.

```json
{
  "op": "effects",
  "root": "/absolute/path/to/worktree",
  "name": "checkout",
  "file": "src/orders.ts"
}
```

Use [batch queries](docs/cli.md#batch-queries) to run up to 32 parser reads against one generation. For repeated reads that tolerate delayed edits, [opt into filesystem events](docs/cli.md#faster-repeated-reads).

**Privacy** · The parser runs locally without telemetry. Optional language servers can run project tooling or fetch dependencies. Use them in trusted workspaces. [Provider setup](docs/architecture.md#providers) · [Rename previews](docs/cli.md#optional-semantic-queries)

## Add a language

The [bundled languages](languages) and third-party extensions use the same package format. Try the [Go example](examples/go) from a checkout of this repository.

```sh
astlynx language check ./examples/go
astlynx install ./examples/go
astlynx language list
```

The next query picks up the new language. Authors can distribute packages through npm, crates.io or a local archive. Read the [language package guide](docs/languages.md) for grammar, query, effect model and provider examples.

## Contributing

Install Git, [rustup](https://rustup.rs/), CMake and the Xcode Command Line Tools on macOS or `build-essential` on Debian/Ubuntu.

```sh
git clone https://github.com/qisoft/astlynx.git
cd astlynx
rustup toolchain install 1.91.0 --profile minimal --component rustfmt,clippy
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

When reporting a missed call or unexpected effect, include a minimal example, the command, the expected result and the output of `astlynx --version`. Remove private source and credentials before [opening an issue](https://github.com/qisoft/astlynx/issues/new).

[Architecture](docs/architecture.md) · [Research](docs/research.md) · [Real-world validation](docs/oss-validation.md) · [Test coverage](docs/acceptance.md) · [Releases](docs/releases.md)

## License

[MIT](LICENSE). Bundled grammars include their upstream license notices.
