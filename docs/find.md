# Find a symbol for a task

Use `find` to get source locations and evidence from one index refresh. Supply the declaration file when different symbols share a name.

```sh
root=$(git rev-parse --show-toplevel)
astlynx find "$root" save --task locate
astlynx find "$root" save --task references --from orders.ts
astlynx find "$root" save --task impact --from orders.ts --limit 12
astlynx find "$root" save --task rename --from orders.ts --max-tokens 4096 --json
```

For MCP, call the `astlynx` tool with an absolute root. It returns JSON by default. Set `format` to `text` for the CLI view or `agent` for compact grouped results. Use `--format agent --expand N` (MCP `format` and `expand`) to show one original rank, including its resolved target when available.

```json
{"op":"find","root":"/absolute/path/to/checkout","name":"save","task":"references","file":"orders.ts"}
```

All four tasks are read-only. They can refresh the local index. They never start a language server, request a replacement name, generate a preview token or edit project files. Use [route](route.md) for a lexical probe or optional verification.

## Read the results

The JSON page identifies the `name`, `task`, `strategy`, `ambiguity` and inferred `evidence`. Read `warnings` alongside `items`. Each item carries a `kind`, `match`, project-relative `path`, one-based `line` and one-based UTF-8 byte `column`. Repeated calls on one line retain separate positions. The optional `context.lines[0]` shows a trimmed excerpt of up to 180 characters. Check `context.clipped` or `context.unavailable` for limitations.

| Task | Items |
| --- | --- |
| `locate` | Indexed declarations (`definition`). Multiple declarations remain ambiguous even when only one fits. |
| `references` | Definitions, direct call candidates (`call`), detected callbacks (`callback`) and other identifier spellings (`reference`), including imports. Filter for `kind == "call"` for direct sites. |
| `impact` | Definitions and direct and upstream caller candidates (`impact`). Only import, local and receiver matches expand. |
| `rename` | The same discovery sites as references with a reminder to verify bindings and preserve aliases. |

For a call to `store(7)` after `import { save as store } from './orders'`, the item has `name: "save"`, `detail: "store"`, `match: "import"` and a `target` location in `orders.ts`. Check the spelling before editing. For a statically injected call such as `deps.write()`, the location points at `write` even when its inferred target is `save`. Unscoped searches can include unresolved imported calls as spelling references. A `name` match indicates unresolved dispatch. A `unique` match relies on a single eligible definition elsewhere. Both are weak evidence. The graph models some callbacks as calls. A visible argument delimiter in the source excerpt lets `find` label these separately. Multiline or unavailable source can leave them classified as calls.

`--from` (MCP `file`) selects the declaration file. A file with no matching declaration yields no sites. Scoped spelling references are restricted to that file and files with a matching named import or re-export. This file-level filter can miss indirect uses and include shadowed identifiers. Dynamic dispatch, unsupported aliases, strings and comments require separate inspection.

## Bounds

`--limit` accepts 1–500, default 40, independently for definitions, graph sites including callbacks, other references and coverage gaps. Reference classification looks at up to 4,096 rows per fact kind and checks up to 128 files with up to 64 imports, aliases and re-exports each. Check `truncated`, `incomplete`, `partial_extraction`, `coverage_truncated` and `skipped` before inferring absence.

For example, an [agent result](cli.md#agent-format) with `2/2`, `partial 30` and `coverage_truncated` shows both ranked sites and reports the first 30 extraction gaps. More gaps exist, so the index may have missed uses. Inspect the same page in JSON before deciding which files to check.

```sh
astlynx find "$root" save --task rename --format agent --limit 30 --budget 1024
astlynx find "$root" save --task rename --json --limit 30
```

Use [output bounds](token-budget.md) with `--max-tokens` or `--budget` (MCP `max_tokens` or `budget`). Check `summary.budget_truncated` and `summary.omitted` for display cuts. A tight cap may leave only a warning. Increase the bound to see more evidence.
