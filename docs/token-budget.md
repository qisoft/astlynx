# Bounding query output

Use `--max-tokens N` or MCP `max_tokens` to cap a successful result. Choose an integer from 128 through 1,048,576. Smaller values cannot reliably carry a warning and its cause, so validation rejects them.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx callers "$root" save --limit 80 --max-tokens 2048
astlynx callers "$root" save --limit 80 --expand 3 --max-tokens 4096 --json
astlynx references "$root" save --max-tokens 1024 --json
astlynx impact "$root" save --max-tokens 2048
astlynx effects "$root" save --max-tokens 2048 --budget 4096 --json
astlynx effects "$root" save --expand 2 --max-tokens 4096
```

MCP arguments for the `astlynx` tool

```json
{"op":"callers","root":"/absolute/path/to/repo","name":"save","limit":80,"expand":3,"max_tokens":4096,"format":"text"}
```

The CLI defaults to text and accepts `--json`. MCP defaults to JSON in the text content block and accepts `"format":"text"` for bounded queries.

## Counting policy

Astlynx uses the final UTF-8 byte length as a conservative token upper bound. A byte-level BPE tokenizer that starts with one token per byte and only merges adjacent tokens can never produce more tokens than that length. For example, a single 🌲 occupies four bytes and consumes four units here. Ordinary English and code can use substantially fewer model tokens. The bound assumes unchanged input bytes, with no normalization that expands the input or insertion of special tokens. It gives no exact model token count. Counting runs locally and needs no vocabulary, model or service.

The cap covers rendered data, JSON escaping, separators, counters, notices and the CLI newline. MCP reserves the same newline byte for consistent page cuts and measures the decoded `result.content[0].text` string. JSON-RPC framing, client-added prompts, errors and model overhead are outside the bound. If both `--budget` and `--max-tokens` are present, the smaller value wins. Ties use `max_tokens`.

[Find](find.md) accepts both output bounds. It returns one task page. Ranked expansion on this page requires the agent format.

## Reading and expanding a page

- Item queries include `callers`, `callees`, `references`, `impact`, `symbols`, `definitions`, `types`, `implementations`, `imports` and `diagnostics`. With a token cap, each item gets a one-based `rank`. Repeat the query with the same scope and `--limit` plus `--expand N` to select that item from the original daemon page. The default page contains up to 40 candidates. A rank outside the page selects no items. Increase `--limit` up to 500 to query more.
- `effects`, `dependency`, `purity`, `determinism`, `idempotence`, `transactions` and `invariants` use the [compact report](cli.md). Filters and ranking precede the display limit. Repeat the same filters with `--expand N` for one complete chain. The default display limit is eight effects, or four with `--summary`.
- Both kinds accept ranks 1–500. An expanded row still has to fit. Raise the cap for a long row. Ranks can change after edits or a refresh.
- The [agent format](cli.md#agent-format) also accepts both budgets on `route`. Its combined page can have up to 1500 ranked rows. Agent views allow expansion without a token cap.
- Other operations, including `--changed` reports, batch, LSP, rename previews and apply, do not accept this option. Query validation runs before dispatch. Approval tokens and edit controls never pass through the output limiter.

## Interpreting omissions

The cap only affects display. The daemon still performs the requested analysis. Top-level `truncated` retains its original traversal or page meaning. Check `summary.omitted` for hidden rows and `summary.budget_truncated` for output pressure. If the cap removes data, `summary.truncated_by` names `max_tokens` or `budget`. Text includes the same cause. Item totals count the daemon page. Effect totals and unknown counts include filtered evidence.

When a page overflows, the renderer first drops optional source excerpts together and sets `summary.context_omitted`. Unavailable-context notices stay with their rows. It then keeps a prefix of whole ranked rows before auxiliary sections such as skipped paths. Counts preserve skipped files and partial extraction, and `verification_omitted` signals a hidden LSP check. For tight effect budgets, risk names and conflict flags can replace detailed property assessments.

A very small cap may leave only a warning with top-level `truncated_by` and the uncertainty counters that fit. Treat a warning-only result as incomplete. Raise the cap to recover details before drawing conclusions about missing callers, safety or purity.
