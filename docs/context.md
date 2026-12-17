# Source context for symbol queries

Use `--context 0` to see the source line at each match. Values from 1 through 10 add up to that many lines on **each** side, stopping at file boundaries. Omit the option for the usual output and no extra source reads. This applies to individual symbol queries, excluding Git change reports and batch entries.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx callers "$root" save --context 0
astlynx references "$root" save --context 2 --json
astlynx impact "$root" save --context 1 --limit 10 --budget 4096
astlynx effects "$root" handle --context 1 --summary --json --budget 4096
```

MCP takes an integer `context` in the same range. With context enabled, `format` defaults to `json`. Set it to `text` for numbered lines.

```json
{"op":"callers","root":"/absolute/path/to/checkout","name":"save","context":0,"format":"text"}
```

## Reading a result

Each JSON item or effect gains a `context` object. For example, a match on line 42 with radius zero could return the following field value.

```json
{"start_line":42,"lines":["  save(order.id); // persist the new order"]}
```

Line numbers start at 1. Lines preserve spaces and omit LF or CRLF terminators. Text output escapes control characters other than tabs. A multiline call retains its starting coordinates. The window centers on the final line of the callee expression. Effects use the explicit `site` or the last step of `chain`. Compact effects retain the same source window. A declaration contract points to its declaration. Source context leaves evidence, traversal limits and uncertainty unchanged.

The daemon checks regular project files against the indexed content digest, including on watch hits. It skips unsafe paths, symlink redirects, missing or changed files, and sites outside the project index such as library code. In those cases the row stays visible with a reason such as `{"unavailable":"stale source"}`. Run again without `--watch` to refresh stale facts. Source lines can contain comments, credentials or other sensitive values. Review them before sharing.

Each query reads at most 64 distinct files once each for context, up to 2 MiB per file and 8 MiB total. A window allows 4 KiB of source text. Successful JSON window values together use at most 64 KiB, excluding field names and unavailable markers. These limits apply before client-side effects filtering and ranking. A window that exceeds a limit gets an unavailable marker.

Use `--budget` or MCP `budget` for a cap on the entire result (1,024–1,048,576 UTF-8 bytes including the CLI newline, excluding JSON-RPC framing). Item pages that exceed the cap drop skipped paths and then whole rows from the end. They report `budget_truncated`, `omitted` and `skipped_omitted` separately from traversal `truncated`. Effects use the existing [compact report counters](cli.md).

## Reproduce the client read comparison

```sh
cargo test --locked --test e2e context::context_read_cost -- --exact --nocapture
```

The test creates three TypeScript files, each importing and calling the same function once. It checks every returned line against the file at the reported location. The task is to inspect all three calls. Measurements include the CLI newline and exclude request framing.

| Client strategy | JSON bytes | Additional reads | Additional source bytes | Total bytes |
| --- | ---: | ---: | ---: | ---: |
| Locations, then whole caller files | 812 | 3 | 2,271 | 3,083 |
| Locations, then exact lines including LF | 812 | 3 | 27 | 839 |
| Inline matching lines with `--context 0` | 959 | 0 | 0 | 959 |

Inline context adds 147 bytes to the initial reply and saves three client reads. It transfers 2,124 fewer bytes than fetching whole files and 120 more bytes than fetching exact lines separately. The daemon still reads the three files locally to verify their contents. This fixture measures client payloads only. It uses no model calls.
