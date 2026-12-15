# Acceptance ledger

| Area | Local evidence | Boundary |
|---|---|---|
| Source, licenses and releases | [Survey](research.md) and Cargo metadata inspection | No competitor runtime benchmark |
| Daemon, CLI, stdio MCP | [Integration tests](../tests/e2e.rs) cover concurrent requests, root rejection and restart | Host configuration and marketplace publication untested |
| Five languages | [Live smoke test](../scripts/live.py) includes TSX and JSX, definitions, references and rename plus cold cross-file TypeScript lookups | Server checks run on macOS |
| Extension | Live reload, removal, replacement, failed update, provider-only package, SCM scope and Wasm analyzer tests. [Package smoke test](../scripts/plugins.py) uses npm by scoped name and a Cargo archive with matching digests through CLI and MCP | Loopback npm fixture. No third-party package published |
| Evidence | Tests cover assignment, increment, event repetition, unknown calls, cycles, aliases, package boundaries, path mappings, re-exports, Web Crypto, syntax recovery, limits, contracts, assertions and ambiguity | Static syntax cannot prove general behavioral properties |
| Installed JS/TS libraries | CLI and MCP tests cover exports, require mode, source maps, nested versions, cache sharing, concurrent writers, late installation, patches, removal and cross-package cycles | Static subset, root-local dependencies only |
| Worktrees | Dirty first scan, untracked files, removal, move, branch switch, three-hop update, unchanged memo and restart | Root path metadata is materialized in full |
| Pinned OSS checkouts | [Five-repository checks](oss-validation.md) cover real definitions, calls, effects, clean Git deltas and concurrent restart | Selected source sites only |
| Resource behavior | [Measurements](benchmarks.md), [raw JSONL](results.jsonl), separate low-budget rejection | Soft RSS sampling, generated workloads |
| Packaging | MIT, README, lockfile, CI workflow, local fmt, Clippy with warnings denied and twenty-five passing integration tests on macOS and Linux arm64 | [GitHub Actions](https://github.com/qisoft/astlynx/actions/workflows/ci.yml) tracks hosted checks. No registry publication |
