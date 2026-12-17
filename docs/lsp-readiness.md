# How complete are LSP references on startup?

By default, Astlynx starts a fresh language server for each semantic query and opens only the requested document. A current parser index, an LSP initialization response and a successful references request answer different questions. The graph records syntax candidates. Initialization tells us which operations the server supports. A successful response tells us which locations that server returned at that moment. None of these establishes workspace-wide completeness.

## Reading a result

Run `astlynx lsp "$PWD" core.ts 1 17 references --json` on a file starting with `export function leaf() {}`. The equivalent MCP arguments use `op: "lsp"`, `method: "references"`, the absolute root, file, line and column. The separate `astlynx references` graph command is unchanged.

Both frontends preserve the raw LSP `result` and return `completeness: "unknown"`, even when multiple files appear. An unavailable provider also reports unknown completeness. Successful responses add two observations.

- `reference_scope` is `empty` for null or no locations, `document_only` for locations confined to the requested URI, or `cross_file` when another URI appears. Unrecognized shapes yield `unknown`.
- `reference_attempts` counts references requests sent to the selected server, including retries for content changes.

With `includeDeclaration: true`, a declaration alone can look like success. For a nonempty document-only result Astlynx waits 1.2 seconds and probes once more if an attempt remains. This also costs time for genuinely local symbols. The probe has a four-second budget including the wait, within the existing 60-second session deadline. It replaces the original response only if it preserves the original locations and adds distinct ones. An error, timeout or unchanged set leaves the first response available. Empty results still get up to three logical requests in total. Each logical request can retry a transient content change up to four times within the deadline.

A server can also return some remote uses while missing others. Astlynx does not automatically retry those replies. When a missed use matters, inspect the relevant consumers and verify changes with project tooling.

## Reproduce locally

Use the repository Rust toolchain with rust-analyzer and rust-src. For the other providers, the following commands use the CI versions and require Node.js and the .NET 10 SDK. Run them in a trusted environment. Language servers can invoke project tools.

```sh
servers="$(mktemp -d)"
npm install --prefix "$servers" typescript@5.9.3 typescript-language-server@6.1.0 pyright@1.1.414
dotnet tool install --tool-path "$servers/bin" csharp-ls --version 0.22.0
PATH="$servers/node_modules/.bin:$servers/bin:$PATH" scripts/lsp-readiness.sh
```

The [runner](../scripts/lsp-readiness.sh) invokes an opt-in Rust test with disposable projects and separate Ledger homes. It uses the first installed built-in provider per language, prints a skip for missing executables and fails on setup or query errors. Inspect the JSON rows for missing or extra locations even when the runner exits successfully. To exercise scoring and the CLI/MCP recovery cases without live providers, run the following from the repository root.

```sh
cargo test --locked --lib lsp::readiness
cargo build --locked
python3 scripts/test_lsp_readiness.py
```

The [fixtures](../src/lsp/readiness.rs) mark one declaration and three calls in two other files per language. Two calls share a line. Labels are stripped before writing the files. Scoring compares unique file paths and zero-based UTF-16 start positions, with declaration presence scored separately. The parser runs first and reports its own caller count. Neither the parser nor the warmed answer supplies expected locations.

Cold measures the first logical `textDocument/references` request **from the declaration** after the normal startup wait (150 ms for TS, JS and Python, 1500 ms for Rust, 2000 ms for C#). It retains transport retries for content changes and bypasses retries on empty or document-only answers. Warm repeats the identical request 2400 ms later in the same process, with no additional files opened. These are fresh processes on a machine with existing filesystem and tool caches. The repeat is a timed observation, with no readiness guarantee.

## Local observations

Three runs on macOS 27.0.1 arm64, debug build, 2026-12-17. All five providers ran each time. Each graph query returned three candidates. Every successful LSP answer included the declaration and had zero extra locations. Uses are totals across three fresh projects per language. Times are medians in milliseconds.

| Language | Provider | Cold uses | Warm uses | Cold request | Warm request | Startup through cold response |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| TypeScript | typescript-language-server 6.1.0 | 9/9 | 9/9 | 38 | 26 | 346 |
| JavaScript | typescript-language-server 6.1.0 | 9/9 | 9/9 | 30 | 28 | 333 |
| Python | pyright-langserver 1.1.414 | 6/9 | 9/9 | 27 | 26 | 349 |
| Rust | rust-analyzer 1.91.0 | 9/9 | 9/9 | 2507 | 26 | 4125 |
| C# | csharp-ls 0.22.0.0 | 9/9 | 9/9 | 685 | 33 | 3180 |

In the third run Pyright returned the declaration alone while the graph already listed three candidates. The same server returned all three calls on the repeat. This run overlapped local checks. The experiment does not isolate a cause or estimate a general failure rate. Eight additional CLI queries on fresh copies of the Python fixture each found all three calls on the first attempt. The [controlled server tests](../scripts/test_lsp_readiness.py) exercise the production recovery path deterministically.

Request time includes client overhead and any transport retries. Startup includes initialization and the configured wait. The last two runs recorded wire counts. Rust needed two wire requests for each cold result after a transient content change. Every other phase in those runs used one. Larger projects, different configurations and other provider versions can behave differently.
