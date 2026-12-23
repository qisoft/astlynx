# Inspect a symbol

Use a single read to ask what a function can do, what depends on it or where a field can change. Every section in a card uses the same index transaction. Inspect does not execute project code, and runs a language server only with `--verify-lsp`.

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

Choose one intent or a nonempty selection of distinct fields. Unrequested sections are skipped, and `coverage` or the line `not checked` names what was skipped. A signature-only lookup says nothing about effects. Effect-based sections share one traversal. For a known field, omitting both options selects state automatically.

| Intent | JavaScript and TypeScript | Other languages |
|---|---|---|
| understand (default) | source, sequence, inputs, uses | signature, callees, callers, effects, properties |
| retry | source, sequence, idempotence, transactions | signature, effects, idempotence, transactions |
| cache | source, inputs, purity, determinism | signature, effects, purity, determinism |
| parallelize | source, sequence, inputs, transactions | signature, effects, transactions |
| refactor | source, uses, impact, tests, invariants | signature, callers, callees, impact, invariants |
| test | source, sequence, inputs, determinism | signature, callees, effects, determinism |
| remove | source, uses, impact, tests | signature, callers, references, impact |
| debug | source, paths, properties | signature, paths, properties |
| state | source, state | signature, state |

Each intent collects evidence for a decision. A cache or retry card cannot establish safety.

- **Identity** includes the name, owner and location on every resolved card. Use `location` alone for the smallest lookup. `signature` is the indexed declaration excerpt, which may be a partial first line. `type` shows an explicit indexed annotation or null.
- **Source** shows exact numbered lines within about 7 KB, more if the declaration itself or a call it only forwards to is longer. A short body is complete. A long one keeps its head, branches, exits, awaits, assignments, calls that stand alone and the lines behind each effect. Presets show the rest of the file as well if it is at most 12 lines, marked as `whole file`. Then come the imports it uses, types of the same file, the code it calls, nearest first, and the module state that the shown code reads with short functions that change it. Longer helpers without effects, long indirect helpers that only change memory and the code behind a modeled call such as `db.insert` are named, not shown. The steps of the last two are listed all the same. With `callers`, `references`, `impact` or `tests` selected, the functions around each use replace the callees. A large class is shown as member heads. Omitted parts are named. A line too wide to show is clipped and marked, and a declaration with clipped lines is not called exact or whole.
- **Sequence** lists effects in evaluation order with their condition, repetition, timing, resource and call chain. Calls in one promise list start before any of them goes on after its first await. The rest of a stored promise comes once the code around it first gives way. It adds what may already have happened when a step fails, including effects of earlier loop rounds, of calls that run at the same time and of a block whose handler or finalizer fails, state that is read before and written after an await, and hints of idempotency keys and transactions. Missing protection is reported as unknown. A handler counts as reachable when its block contains anything that could throw, even if this run would not, so its effects are an upper bound. A value that can be one of several objects is followed for each of them, with the object named in the condition.
- **Inputs** are module, receiver, captured and environment values (such as `process.env` and `process.cwd()`) that the function reads, with their writers and escapes. `no writer found` is weaker than constant.
- **Uses** resolves bindings, including aliases, re-exports, values in object literals and arrays, and member access on a known receiver. Unresolved spellings are kept apart from unrelated declarations of the same name.
- **Navigation** includes direct `callers` and `callees`, distinct direct `dependencies`, two-level `impact`, project-wide spelling `references` and candidate `tests`. Use the dedicated impact command for deeper traversal.
- **Behavior** includes `effects`, `throws`, `mutations`, `unknowns` and representative `paths`.
- **Properties** include `purity`, `determinism`, `idempotence`, `transactions` and `invariants`. Request all with `properties`. Unknown means no supported conclusion. `the result depends only on arguments and constants` needs every call to be followed and a known source for each part of the result.
- **State** includes `reads`, `writes` and `state` for both. Methods like Map.set, `delete` and unclassified receiver calls count as possible writes. In other languages state comes from spelling candidates in up to 64 files.

Every effect-based card starts with one line per effect kind. It covers all steps, whatever the display limit is. `0..1` means that some path skips the effect and `1..2` that it runs at least once and at most twice per normal return. `~` marks a model or name match and `?` an unresolved call.

## Selecting a declaration

```sh
astlynx inspect "$root" Cart.save
astlynx inspect "$root" save --owner Cart
astlynx inspect "$root" save --from src/cart.ts --line 42 --column 3
```

The owner is the class or object literal that holds the member. Positions are one-based and belong to `--from`. Ambiguous results list each candidate with owner and location. An interface that merges with a class of the same file is listed as another declaration of it.

## Limits and follow-ups

Unresolved and ambiguous cards always report incomplete analysis. Use `--limit 1..500` for the number of examples per section (default 12). Inspect `more`, `output_limited`, `truncated`, `incomplete` and skip notices before interpreting absence. Use JSON for all fields. Use `--watch` only if delayed change detection is acceptable.

Save a declaration and request just the missing evidence on the next turn.

```sh
astlynx inspect "$root" checkout --save-result
astlynx inspect "$root" --handle R0123456789abcdef --select paths --limit 3
astlynx inspect "$root" --compare R0123456789abcdef
```

Replace the example handle with the returned value. Existing [handle rules](handles.md) check the root and generation. The exact position stays with the handle. Field-only declarations cannot be saved. Handles exclude watch mode.

`--compare` is for the turn after an edit. It finds the declaration again by file, owner and name, repeats the analysis and returns only changed facts, facts that moved in the order of steps, changed files behind the card and candidate tests. Large cards are saved in brief: texts are clipped and the lists shortened, and the current side is shortened the same way. `gaps` names what either side did not analyze completely. If the name is gone or occurs twice, the result is unbound and lists candidates. Pass a name, file and line to choose one. Comparing never writes and does not renew the handle. Edits keep their own [preview and approval](edits.md).

A [batch](cli.md#batch-queries) accepts up to eight inspect queries.

`--verify-lsp` asks the language server about one unresolved call that blocks the analysis, then repeats the walk with its answer. The rest of the card stays inferred. An unavailable server or a changed source is reported in `verification`.

## JS and TS evidence

Inspect parses the declaration and the project code it reaches with Oxc and walks it without executing it. Constants, omitted defaults and the identity of arrays and objects follow arguments through calls. `time(0)` therefore does not read the clock of `time(now = Date.now())`, and two calls on one array share a resource. Exclusive branches are not added up. When a value is unclear, both branches and every known implementation stay visible.

Effects of libraries depend on the import, not on the method name. An aliased axios client is a network call and a local object with a `post` method is not. A callback runs now, later or an unknown number of times depending on its receiver. Unknown receivers stay unresolved calls.

The walk is bounded by files, bytes, steps and call depth. Reaching a bound marks the card incomplete. Reflection, prototypes changed at run time, computed names, proxies, code outside the index and the behavior of remote systems are out of reach.

## Evaluate complete decisions

The [decision benchmark](decision-benchmark.md) measures whole agent sessions on edits and decisions with executable checks. The older probe below only checks that cards contain expected evidence.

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
