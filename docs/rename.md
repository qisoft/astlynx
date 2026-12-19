# Reviewing a rename

Use two calls for a symbol rename, regardless of the number of replacements. Start in a trusted, recoverable checkout with a [configured language server](architecture.md#providers). No preliminary search or coordinate lookup is needed when you know the symbol and, for ambiguous names, its declaration file.

1. Preview by name. Review the replacement sites, warnings and residual candidates. JSON reports `outcome: "approval_required"` for a usable plan. If the provider is unavailable, the outcome is `unavailable` and there is no token.
2. Only after approval, run `astlynx rename "$root" --apply TOKEN_FROM_PREVIEW --json`. A successful `outcome: "verified"` means every changed file matched the approved bytes. Apply performs this check itself. The client matches the returned `verification.plan_id` against the BLAKE3 digest of the submitted token. A missing or mismatched identifier requires inspecting the files before retrying.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx rename "$root" persist store --preview --from orders.ts
astlynx rename "$root" persist store --preview --from orders.ts --json
```

Before exposing the token, the client validates the recorded WorkspaceEdit, original file digests and displayed coordinates against the saved plan. Choose one preview format. The text preview lists every replacement grouped by file, with 1-based line and UTF-16 column. Each replacement covers the exact old identifier and uses the same new name. Review these sites and warnings before approving that token. Start with JSON if you need the raw WorkspaceEdit. A new preview may produce a different plan.

The `review` object records pre-edit locations, edit category hints, and counts of collected residuals. The selected definition counts as a declaration. Import and call hints depend on available syntax, and other sites are grouped as other. Unresolved reference counts remain unknown (null).

Symbol lookup requires one exact indexed definition. Omit `--from` when the name is unique across the checkout. The file selects a declaration and still allows edits in other files. If lookup fails or finds several definitions in one file, choose a position explicitly with `astlynx rename "$root" orders.ts 1 11 store --json`. Positions use one-based lines and UTF-16 columns. Both forms ask the same language server for edits. A symbol preview also checks that the edits include the selected definition.

The [MCP tool](cli.md#mcp) takes these arguments for the two separate calls. Send the second call only after review. Use `"format":"text"` for a compact response. JSON is the default.

```json
{"op":"rename","root":"/absolute/project","name":"persist","new_name":"store","file":"orders.ts","preview":true}
```

```json
{"op":"apply","root":"/absolute/project","token":"TOKEN_FROM_PREVIEW"}
```

For a positional MCP preview, replace `name` and `preview` with `line` and `column` and supply `file`. Successful JSON previews include the following fields.

| Field | What to review |
| --- | --- |
| `definition` | The resolved declaration path, line and UTF-16 column for a symbol preview. |
| `summary` | Original and new names, total edits and counts grouped by relative file path. |
| `review.checks` | The client matched the saved plan (`saved_plan`), checked the original `file_hashes` and reproduced all `edit_positions`. The two counts cover edited files and individual replacements respectively. `definition_in_edits` is true for a selected declaration and null for a positional request. |
| `review.parser` | A repository diagnostics page from the same index generation. `items` and `partial_extraction` each hold up to 16 rows. Check `truncated` and `coverage_truncated` separately. Parser coordinates use one-based **byte** columns. |
| `review.syntax_unavailable` | Edited paths where a syntax tree was unavailable for classifying replacements. |
| `warnings` | Limits on semantic coverage and any skipped files or scan limits. |
| `result` | The complete language server WorkspaceEdit. Its ranges use zero-based lines and UTF-16 columns. These are the only proposed replacements. |
| `residuals.hits` | Other occurrences of the original identifier. Each has a relative path, one-based line and UTF-16 column **before** the edits, and a context hint. |
| `residuals.incomplete_edited_files` | Edited paths the lexical scan skipped, searched only in part or never reached. An empty array indicates that it finished searching every edited file. Missing coverage fields from an older daemon mean unknown. |
| `token` | The local plan identifier for the validated WorkspaceEdit. Keep it until review is complete. |

For example, renaming a function called `save` can leave a comment mentioning `save`, a string literal `"save"`, a lookup such as `handlers["save"]` or an unrelated method called `save`. Inspect each candidate. Tree-sitter supplies best-effort hints of `comment`, `string`, `dynamic_access` (index expressions) or `other`. Files without a syntax tree use `unknown`. Every candidate is ambiguous. Context cannot establish whether the same symbol is involved.

Matching is case-sensitive and treats alphanumeric characters, underscores and dollar signs as identifier characters. The scan removes only exact validated edit spans, including when several occurrences share a line. Escaped text, computed names, language-specific identifier rules and aliases can lead to missed or unrelated hits. The full name is used for matching even when `identifier_truncated` indicates that the display name exceeded 128 characters.

## TypeScript re-exports

When the TypeScript server proposes preserving an unaliased export as `newName as oldName`, Astlynx requests a second rename with `providePrefixAndSuffixTextForRename` disabled. This extra server session can increase preview time. The CLI and MCP use the same check. For example, renaming `act` to `perform` through `export { act } from "./impl"` updates downstream imports and calls. An explicit `export { act as stable }` becomes `export { perform as stable }`, and callers of `stable` keep that name.

The second edit must include every original site and use only the requested identifier. Astlynx checks the export syntax and locally resolved uses of renamed imports. Additional sites must be named imports, their resolved uses, named re-exports or direct properties of namespace imports. Astlynx refuses edits to explicit aliases, shadowed local bindings and shorthand properties. It checks direct namespace members in both expressions and qualified type names. Newly reached imports must resolve through indexed, named re-exports back to the original export. An unedited star-export bridge or an unresolved module can prevent that proof. Astlynx also refuses a retry when an edited file contains a bare `export *` because that export could already expose the new name. It also refuses mixed-language edits and potential name collisions, including an existing target identifier in an unrelated scope of an edited file. The server still determines which files participate. Check the preview and run your project's type checker after applying.

## Hybrid review

Opt in when you may need to investigate a native plan or replace it with a hand-picked list. Start with a symbol preview. Suppose `orders.ts` begins with `export function persist() {}` and `caller.ts` contains `import {persist} from './orders'` followed by `persist()` on the next line.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx rename "$root" persist store --preview --from orders.ts --hybrid --json
```

* If the plan is complete and approved, use the normal separate `apply` call with its token.
* To investigate before deciding, run `astlynx references "$root" persist --cross-check --context 1 --limit 30 --json`. This [bounded comparison](cli.md) checks graph locations against exact source spellings. Inspect the source, warnings and possible misses. Calls, strings, comments and other symbols can share the same spelling. A read leaves the current token valid.
* To refuse the plan, run `astlynx decline "$root" --hybrid`. This revokes the token without editing files. You can stop, investigate further or submit a replacement preview. If lookup fails or the provider is unavailable, you can still investigate and preview explicit sites for the requested names.

After inspection, supply the **entire** replacement plan, including the declaration. Graph columns count UTF-8 bytes. [Explicit edits](edits.md) require 1-based UTF-16 columns in the original source. Review each spelling and binding before using it. Never convert search hits directly into edits.

```sh
astlynx edit "$root" - --hybrid --preview --json <<'JSON'
[
  {"file":"orders.ts","line":1,"column":17,"old":"persist","new":"store"},
  {"file":"caller.ts","line":1,"column":9,"old":"persist","new":"store"},
  {"file":"caller.ts","line":2,"column":1,"old":"persist","new":"store"}
]
JSON
```

Review this new preview independently. Only after approval run `astlynx apply "$root" LATEST_TOKEN --json`. Check the verification, diff and project tests. The explicit path validates identifier tokens and file freshness. You remain responsible for semantic scope and completeness.

For MCP, send the following as separate tool arguments as needed. The last call requires a fresh approval of the latest preview.

```jsonl
{"op":"rename","root":"/absolute/project","name":"persist","new_name":"store","file":"orders.ts","hybrid":true}
{"op":"references","root":"/absolute/project","name":"persist","cross_check":true,"context":1,"limit":30}
{"op":"decline","root":"/absolute/project","hybrid":true}
{"op":"edit","root":"/absolute/project","hybrid":true,"edits":[{"file":"orders.ts","line":1,"column":17,"old":"persist","new":"store"},{"file":"caller.ts","line":1,"column":9,"old":"persist","new":"store"},{"file":"caller.ts","line":2,"column":1,"old":"persist","new":"store"}]}
{"op":"apply","root":"/absolute/project","token":"LATEST_TOKEN"}
```

CLI and MCP share one hybrid plan per canonical root in the same Astlynx home. Starting another hybrid symbol preview resets the target. Each hybrid edit must keep the original spelling pair. Once the daemon starts a hybrid preview it revokes the previous plan, even if validation fails. Identical previews also get distinct tokens. Discard old tokens on any error. Concurrent requests for the same plan may fail as busy. Use a separate checkout or private home for independent sessions. Ordinary previews keep their own tokens. Always include `--hybrid` or `"hybrid":true` on both preview types and on decline. Apply takes only the root and token.

## Compact agent view

Use `--format agent` for symbol, position or saved declaration previews and for either apply command. MCP accepts `"format":"agent"` on each call independently. The default CLI and MCP formats stay the same.

```sh
astlynx rename "$root" persist store --preview --from orders.ts --format agent
# Only after reviewing the complete preview
astlynx rename "$root" --apply TOKEN_FROM_PREVIEW --format agent
```

```json
{"op":"rename","root":"/absolute/project","name":"persist","file":"orders.ts","new_name":"store","format":"agent"}
```

```json
{"op":"apply","root":"/absolute/project","token":"TOKEN_FROM_PREVIEW","format":"agent"}
```

Each quoted path groups all replacement starts in the **original** file, including in the apply report. Read `"orders.ts" 2:10 8:3` as two replacements of the full old name, starting at line 2 column 10 and line 8 column 3. Lines and UTF-16 columns start at 1. The preview identifies the selected definition or requested position. Apply shows the byte verification result and any failures.

Read the checked plan and the advisory evidence separately. For example, a preview can include these lines.

```text
Checked saved plan · file hashes=2 · edit positions=3 · definition included
Edited files · residual scan complete
Collected lexical hits outside edits · 1 in edited files · 0 elsewhere
? edited "orders.ts" 12:8 dynamic_access
Repository parser extraction gaps=2 · 0 in edited files
```

Inspect the lookup at line 12 before approving. The two parser gaps are in other files and may still hide references. A truncated parser page leaves further overlap unknown. The repository scan can also reach its limit after it has searched every edited file. These limits apply to advisory evidence. An incomplete **edit list** blocks approval.

Text and agent previews show all collected hits in edited files, up to three elsewhere, and the total by context. Rows starting with `?` are candidates for review and never enter the plan. The preview identifies parser findings and index skips affecting edited paths. Use JSON for the full collected lists, including skipped paths and the WorkspaceEdit. Even with zero hits, semantic coverage, name conflicts and unresolved references remain unknown. Apply requires separate explicit approval.

The token appears last, after all planned sites. Missing or inconsistent edit coordinates suppress it. Both interfaces reject `budget`, `max_tokens`, `limit` and `expand` for this view before dispatch. If your client clips output, review the complete plan before applying.

Run `cargo test --locked --test rename agent_preview_and_apply_keep_all_sites_and_verification -- --nocapture` to compare complete CLI previews in UTF-8 bytes including the trailing newline. Absolute paths in the WorkspaceEdit affect JSON size.

## Coverage and limits

The advisory scan checks validated edit documents first, including tracked sources covered by a later ignore rule. Safety and size exclusions still apply. It then walks other visible files under the checkout in sorted directory order. It covers installed parser extensions, Markdown (`.md`) and plain text (`.txt`). It respects ignore files, omits standard build and dependency directories, the Astlynx data directory and common sensitive names such as `credentials` and `secrets`. It includes no source excerpts. Filename filters cannot identify every sensitive file. Keep private paths outside the checkout or ignored.

- `scanned` counts files searched. `skipped` counts walk errors and candidates skipped for safety, read errors, invalid UTF-8, NUL bytes, paths over 512 bytes or files over 2 MiB. Links are never followed. Excluded directories and out-of-scope files are outside these counts.
- `truncated` signals an early stop. The `limit` field identifies the first exceeded limit of 100 hits, 50,000 walk entries or 64 MiB of input. An empty list cannot establish semantic completeness.

## Applying the approved edits

After reviewing the full edit, run `astlynx rename "$root" --apply TOKEN_FROM_PREVIEW` (equivalently `astlynx apply "$root" TOKEN_FROM_PREVIEW`) or use MCP with `op` set to `apply`, the same `root` and the returned `token`. Residuals never enter the stored plan and are never applied. If the language server is unavailable there is no lexical fallback for writing files.

Apply rechecks the indexed generation and affected file hashes. Changes to unindexed text such as Markdown may change the advisory report without invalidating the token. Rerun preview after manual changes. Avoid concurrent writers and inspect the resulting diff. Replacement is atomic per file, with [no multi-file rollback](architecture.md).

## Checking the result

Apply consumes the token, re-reads each changed file and compares its bytes with the expected result. The JSON response retains `changed` and adds `verification.matches_plan`, `verification.failed`, `summary`, `warnings` and a fresh `residuals` scan. Use `--json` with the CLI alias for these details. If the bytes differ or verification is missing, malformed or contradictory, the CLI exits unsuccessfully and MCP sets `isError`. Check the CLI exit status or MCP `isError` before using the outcome. Files may already have changed on error. Inspect the diff before taking further action. If an outdated daemon returned an incomplete report, restart it after upgrading and preview any remaining work again. Astlynx makes no repair attempt.

The new scan uses **post-edit** coordinates and searches the current checkout without excluding any spans. For example, a comment after a longer replacement moves to a later column. `residuals.applied` stays false because these candidates remain untouched. A byte match confirms the approved replacements only. Review remaining matches and run the project's checks to catch missed references or name conflicts.
