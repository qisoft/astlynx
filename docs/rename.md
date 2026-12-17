# Reviewing a rename

Run a preview in a trusted, recoverable checkout with a [configured language server](architecture.md#providers).

```sh
root="$(git rev-parse --show-toplevel)"
astlynx rename "$root" orders.ts 1 11 store --json
```

The [MCP tool](cli.md#mcp) accepts the same request with `op` set to `rename`, the absolute `root`, `file`, one-based `line` and UTF-16 `column`, and `new_name`. Both interfaces return the following fields on success.

| Field | What to review |
| --- | --- |
| `result` | The complete language server WorkspaceEdit. Its ranges use zero-based lines and UTF-16 columns. These are the only proposed replacements. |
| `residuals.hits` | Other occurrences of the original identifier. Each has a relative path, one-based line and UTF-16 column **before** the edits, and a context hint. |
| `token` | The local plan identifier for the validated WorkspaceEdit. Keep it until review is complete. |

For example, renaming a function called `save` can leave a comment mentioning `save`, a string literal `"save"`, a lookup such as `handlers["save"]` or an unrelated method called `save`. Inspect each candidate. Tree-sitter supplies best-effort hints of `comment`, `string`, `dynamic_access` (index expressions) or `other`. Files without a syntax tree use `unknown`. Every candidate is ambiguous. Context cannot establish whether the same symbol is involved.

Matching is case-sensitive and treats alphanumeric characters, underscores and dollar signs as identifier characters. The scan removes only exact validated edit spans, including when several occurrences share a line. Escaped text, computed names, language-specific identifier rules and aliases can lead to missed or unrelated hits. The full name is used for matching even when `identifier_truncated` indicates that the display name exceeded 128 characters.

## Coverage and limits

The advisory scan checks validated edit documents first, including tracked sources covered by a later ignore rule. Safety and size exclusions still apply. It then walks other visible files under the checkout in sorted directory order. It covers installed parser extensions, Markdown (`.md`) and plain text (`.txt`). It respects ignore files, omits standard build and dependency directories, the Astlynx data directory and common sensitive names such as `credentials` and `secrets`. It includes no source excerpts. Filename filters cannot identify every sensitive file. Keep private paths outside the checkout or ignored.

- `scanned` counts files searched. `skipped` counts walk errors and candidates skipped for safety, read errors, invalid UTF-8, NUL bytes, paths over 512 bytes or files over 2 MiB. Links are never followed. Excluded directories and out-of-scope files are outside these counts.
- `truncated` signals an early stop. The `limit` field identifies the first exceeded limit of 100 hits, 50,000 walk entries or 64 MiB of input. An empty list cannot establish semantic completeness.

## Applying the approved edits

After reviewing the full edit, run `astlynx apply "$root" TOKEN_FROM_PREVIEW` or use MCP with `op` set to `apply`, the same `root` and the returned `token`. Residuals never enter the stored plan and are never applied. If the language server is unavailable there is no lexical fallback for writing files.

Apply rechecks the indexed generation and affected file hashes. Changes to unindexed text such as Markdown may change the advisory report without invalidating the token. Rerun preview after manual changes. Avoid concurrent writers and inspect the resulting diff. Replacement is atomic per file, with [no multi-file rollback](architecture.md).
