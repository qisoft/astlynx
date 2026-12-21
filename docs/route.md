# Adaptive search

Use `route` to choose a search for one task. Existing commands keep their behavior.

```sh
root=$(git rev-parse --show-toplevel)
astlynx route "$root" buildInvoice --task locate
astlynx route "$root" buildInvoice --task references --limit 10 --json
astlynx route "$root" save --task impact --verify-lsp
astlynx route "$root" save --task rename --json
```

For MCP, call the `astlynx` tool with an absolute root. The default response is JSON. Set `format` to `text` for the CLI view.

```json
{"op":"route","root":"/absolute/path/to/checkout","name":"save","task":"references","limit":10}
```

## Choosing a strategy

| Task | First search | Graph results |
| --- | --- | --- |
| `locate` | Exact text, likely declarations first | Definitions, falling back to references if no definition was indexed |
| `references` | Exact text, likely uses first | Identifier references, definitions and direct callers |
| `impact` | Graph | Transitive caller candidates and definitions |
| `rename` | Graph | References, definitions and direct callers for read-only inspection |

**Rename is analysis only.** It accepts no replacement, produces no edits or approval token, and never invokes an LSP rename. Verify the intended definition, aliases, strings and dynamic uses before making a change.

The lexical probe accepts a case-sensitive name of 1–180 alphanumeric characters, underscores or dollar signs. These same characters define word boundaries. The probe reads UTF-8 files with installed parser extensions, respects local ignore rules and standard Astlynx directory exclusions, and skips symlinks. The probe itself runs without opening the graph database. If the scan is incomplete and finds zero hits, an already indexed root falls back to a graph refresh. A root without an index keeps the partial lexical result. Ignored tracked files can appear in the graph even when absent from the probe.

More than eight matches, multiple likely declarations, or repeated hits without a clear declaration trigger a normal graph refresh. Declaration hints use keywords and method-like signatures. They can miss collisions or match comments. The thresholds are heuristics. For example, a single declaration plus one call can stay lexical, while two declarations of the same name can switch to the graph even with `--limit 1`.

The probe considers up to 8,192 walk entries and reads at most 16 MiB of source, with a 2 MiB per-file cap. Reaching a bound or skipping invalid UTF-8 can leave a partial lexical answer, even with zero matches. Use an explicit [parser query](cli.md#commands) for broader coverage. Graph searches use the normal indexing and traversal limits.

## Reading the result

- `strategy` is `lexical` or `graph`. Read `reason`, `ambiguity`, `evidence` and `basis` together. Lexical ambiguity is unknown. A single indexed definition still leaves binding and coverage uncertain.
- `item_kind` describes the primary `items`. Each location has a relative path, a one-based line and a one-based UTF-8 byte column. Lexical rows include `declaration_hint`. Graph results can include a separate `definitions` array and direct calls under `calls.items`. Calls may overlap references or expose aliases.
- `--limit` sets rows per section from 1 to 500, default 40. Check `truncated` for omitted rows, traversal bounds or a partial probe. Also check lexical `scan_incomplete` and any graph `skipped` paths. Missing candidates do not prove absence.

When the parser reports extraction gaps, graph results set `incomplete` and list the affected sites in `partial_extraction`. The same per-section limit applies here. `coverage_truncated` indicates additional gaps beyond that limit.

## Optional verification

Only `--verify-lsp` (MCP `verify_lsp: true`) requests a language server. This selects the graph and checks the first returned name-only call using the existing definition verifier after the index transaction. For impact, inspect `items`. For other tasks, inspect `calls.items`. No eligible call means no provider starts. A check can start subprocesses and try fallback providers. Use `--provider CMD` (MCP `provider`) with verification to select a configured command.

Inspect the call's `verification` for provider evidence or `unavailable`. The check leaves the inferred candidate list intact. It does not validate every reference or establish rename safety.
