# Editing explicit identifier positions

Use `edit` when you already know every site to change. One request previews one spelling change at multiple positions, without starting a language server. For symbol discovery and semantic edits, use [rename](rename.md). The [batch](cli.md#batch-queries) operation accepts only parser reads.

Suppose `a.ts` starts with `save(save())` and `b.ts` starts with `save()`. Preview all three sites together.

```sh
root="$(git rev-parse --show-toplevel)"
astlynx edit "$root" - --json <<'JSON'
[
  {"file":"a.ts","line":1,"column":1,"old":"save","new":"persist"},
  {"file":"a.ts","line":1,"column":6,"old":"save","new":"persist"},
  {"file":"b.ts","line":1,"column":1,"old":"save","new":"persist"}
]
JSON
```

You can also pass a quoted JSON array in place of `-`. Omit `--json` for a grouped text preview. The optional `--preview` flag makes the intent explicit. Either form leaves source files untouched. The local index and approval plan live in the private Astlynx data directory.

For MCP, pass the same array in `edits`. JSON is the default. Use `"format":"text"` for grouped output.

```json
{"op":"edit","root":"/absolute/project","edits":[
  {"file":"a.ts","line":1,"column":1,"old":"save","new":"persist"},
  {"file":"a.ts","line":1,"column":6,"old":"save","new":"persist"},
  {"file":"b.ts","line":1,"column":1,"old":"save","new":"persist"}
]}
```

## Review and apply

Review the returned `edits`, grouped locations, warnings and [advisory residuals](rename.md#coverage-and-limits). Unlisted occurrences stay untouched. Each span must match a complete identifier token recognized by the project parser. Text in comments and string literals is refused. Check every position for unrelated symbols. The operation has no scope, keyword or collision checks and cannot establish completeness.

Only after approval, run `astlynx apply "$root" TOKEN_FROM_PREVIEW` or send a separate MCP call.

```json
{"op":"apply","root":"/absolute/project","token":"TOKEN_FROM_PREVIEW"}
```

Apply checks the token, root, fresh index generation, original file hashes and exact positions again. It stages all replacements, rechecks all inputs, then checks each file again immediately before replacing it atomically and verifies the resulting bytes. A successful apply consumes the stored plan. Inspect `changed` and `verification.matches_plan`, review the diff and run project checks. After a stale plan, preview again. A crash or competing writer can leave partial changes across files. Use a recoverable checkout, avoid concurrent writes and inspect any failure before retrying. Tokens provide freshness checks for trusted clients.

## Input rules

- Supply all five fields per site. Use one identical, case-sensitive `old` and `new` pair throughout. Both names must differ. Each must fit in 128 UTF-8 bytes and be a JavaScript identifier name containing only alphanumerics, underscores and dollar signs. Matching checks both boundaries, including Unicode identifier continuations. Escaped spellings are unsupported.
- Use positive, 1-based lines and UTF-16 columns in the original text. LF starts a new line. An emoji such as 😀 occupies two code units. Sites can arrive out of order. Duplicate, overlapping, partial, missing or mismatched sites invalidate the whole preview.
- Use normalized project-relative paths with forward slashes, at most 512 UTF-8 bytes. Absolute paths, empty components, dot components, backslashes, colons and control characters are rejected. Targets must be ordinary indexed UTF-8 files outside the data directory. Links, read-only or set-ID files, and NUL bytes are refused.
- Supply 1–512 sites in at most 64 files, with at most 128 KiB of array JSON. The CLI bounds the original input. MCP bounds the compact encoding of the decoded array within a 1 MiB request frame. The input files may total at most 16 MiB. Each file must fit within 2 MiB before and after the edit. Use unique JSON keys. Watch mode, provider options, additional targets and inline approval are rejected.
