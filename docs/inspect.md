# Inspect a symbol

Use a single read to ask what a function can do, what depends on it or where a field can change. Every section in a card uses the same index transaction. Inspect does not run a language server or execute project code.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx inspect "$root" checkout
astlynx inspect "$root" checkout --from src/orders.ts --intent retry
astlynx inspect "$root" checkout --select signature,dependencies,effects,idempotence --json
astlynx inspect "$root" cursor --select reads,writes
```

MCP accepts the same operation. The CLI defaults to text, MCP to JSON. Both accept the compact agent view. In MCP pass an array for select.

```json
{"op":"inspect","root":"/absolute/project","name":"checkout","select":["signature","effects","idempotence"],"file":"src/orders.ts","format":"agent"}
```

## Choosing a view

Choose one intent or a nonempty selection of distinct fields. Unrequested graph sections are skipped. A signature-only lookup does not traverse dependencies. Effect-based sections share one traversal even if several properties are requested. For a known field, omitting both options selects state automatically.

| Intent | Selected fields |
|---|---|
| understand (default) | signature, callees, callers, effects, properties |
| retry | signature, effects, idempotence, transactions |
| cache | signature, effects, purity, determinism |
| parallelize | signature, effects, transactions |
| refactor | signature, callers, callees, impact, invariants |
| test | signature, callees, effects, determinism |
| remove | signature, callers, references, impact |
| debug | signature, paths, properties |
| state | signature, state |

Each intent collects evidence for a decision. A cache or retry card cannot establish safety. For example, a clock read in a default parameter may be irrelevant when the caller provides that argument. A transaction call may cover only some writes.

- **Identity** includes the name and location on every resolved card. Use `location` alone for the smallest lookup. `signature` is the indexed declaration excerpt, which may be a partial first line. `type` shows an explicit indexed annotation or null.
- **Navigation** includes direct `callers` and `callees`, distinct direct `dependencies` grouped by target and spelling, two-level `impact`, and project-wide spelling `references`. File scope selects the declaration. Spelling queries may include homonyms and omit aliases. Use the dedicated impact command for deeper traversal.
- **Behavior** includes reachable `effects`, `throws` for error sites, `mutations`, `unknowns` and representative `paths`. Each effect summary keeps the terminal location and the first known guard and callback timing along its path. Ask for paths to see intermediate calls. A syntactically proven operation can still be unreachable.
- **Properties** include `purity`, `determinism`, `idempotence`, `transactions` and `invariants`. Request all with `properties`. Unknown means no supported conclusion. Effect-based queries include conflict and unknown counts even when the evidence rows are omitted.
- **State** includes `reads`, `writes` and `state` for both. Use the bare field name and optional file. JS and TS candidates distinguish direct writes and read-modify-write expressions like increments. Each read-modify-write appears in both projections. Unknown accesses remain visible in both. Positions come from spelling references across the project. Object identity, destructive method calls, destructuring, aliases and escapes require separate verification. State uses hash-checked source from up to 64 files and 8 MiB. Other languages retain locations with unknown access.

## Limits and follow-ups

A card resolves one declaration. Ambiguous results include locations. Retry with `--from`. Unresolved and ambiguous cards always report incomplete analysis. Use `--limit 1..500` for the number of examples per section (default 6). Observed counts apply to bounded lookups, including up to 500 navigation results. Inspect `more`, `output_limited`, `truncated`, `incomplete` and skip notices before interpreting absence. The text view summarizes skipped files by count. Use JSON for paths. Use `--watch` only if delayed change detection is acceptable.

Save a declaration and request just the missing evidence on the next turn.

```sh
astlynx inspect "$root" checkout --select signature,properties --save-result
astlynx inspect "$root" --handle R0123456789abcdef --select paths --limit 3
```

Replace the example handle with the returned value. Existing [handle rules](handles.md) check the root and generation. A handle pins the declaration, not external package contents. Each follow-up computes the requested sections anew. Field-only declarations cannot be saved. Handles exclude watch mode.

## JS and TS evidence

A simple parameter callback with no statically injected identifier is a dispatch boundary. It cannot inherit the behavior of another method solely because their names coincide. Mutation targets distinguish local rebinding, arguments, receivers, captures, module bindings and possible aliases. Bare local counter updates remain visible but do not by themselves raise a purity or repeatability risk. Typed array mutators are inferred from parameter annotations. A later call through a local alias of a modeled function can retain a guard from its assignment. A spelling or annotation can be misleading.

The engine records a nearby branch or default-argument condition and distinguishes inline callbacks passed as arguments from returned closures. Callback timing depends on the consumer. A factory invoked during variable initialization can return a callable implementation. Its effect model matches in returned code are candidates, and the factory remains an unknown boundary. These lexical rules do not model general data flow, execution order or path feasibility.

## Evaluate complete decisions

```sh
cargo build --release --locked
python3 scripts/comprehension.py
uv run --with tiktoken python scripts/comprehension.py --tokens
```

The offline run exercises 12 labeled TypeScript questions and six scripted strategies. The rg script reads matching files and follows their local imports one level. Classic runs explain. Default requests a normal card. Intent chooses a task preset. Full requests a broad set of sections including chains and state. Projection uses manually chosen fields for each question. Full and projection must contain the expected evidence fragments. Fragment presence is a smoke test, not a model score. Optional tokenization measures stdout in o200k_base, excluding requests and model decisions.

The live mode uses the existing [subscription CLI harness](agent-benchmark.md) and consumes quota. Choose a provider and model explicitly. It adds rg plus agent-lsp, which requires agent-lsp and typescript-language-server on PATH. Use `--modes rg classic full projection` to omit that arm.

```sh
python3 scripts/comprehension.py --live --provider codex --model "$MODEL" --trials 5 > target/decisions.jsonl
```

Each session can search with rg and read source. The projection agent chooses its own fields. The verifier checks the decision and exact evidence lines, including negative answers. Compare success rate, wrong decisions, tokens per success including failures, elapsed time, tool and model calls, raw search and file lines, and successes without extra file reads. Source fragments embedded in cards contribute to token usage but not the raw line count. Keep cache reads separate. The tiny corpus does not establish savings in real projects.
