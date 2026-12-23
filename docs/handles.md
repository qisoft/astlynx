# Reuse a declaration search

Use an absolute project root on every request. Add `--save-result` to
`definitions ROOT NAME` or `symbols ROOT [NAME]` to keep the returned page
in the daemon. A nonempty page includes a short `handle` in JSON. Text output, including `--format agent`,
shows the handle and numbers each declaration starting at 1.

```sh
root=$(git rev-parse --show-toplevel)
astlynx definitions "$root" persist --save-result
# Example output
# Result: R7de140a19233beef
# #1 lib/orders.ts:4:17 persist <module>
# #2 lib/users.ts:7:17 persist <module>

id=R7de140a19233beef  # use the handle from your search
astlynx expand "$root" "$id" 2 --context 3
astlynx impact "$root" --handle "$id" --item 2 --limit 10 --cross-check
astlynx rename "$root" --handle "$id" --item 2 persistUser
```

Omit the item number only for a single declaration on an untruncated page.
The handle addresses the page selected by `--limit` (default 40, maximum
500), before display budgets or `--expand` filters. Repeat the search with
a narrower scope such as `definitions ROOT NAME --from FILE` if needed.

- `expand` returns the selected declaration and its [source window](context.md).
  The default is two surrounding lines on each side. Use `--context 0` for
  just the declaration line.
- `impact` runs the existing inferred graph query scoped to the saved file
  and name. With `--cross-check`, the text scan uses the saved symbol name.
  If that file contains multiple declarations with the same name,
  the graph cannot separate them and the request fails. `inspect --handle`
  keeps the exact position and works in that case.
- `inspect --compare` takes the handle of a card after its files changed.
  It is the only read that accepts an older generation. See
  [inspect](inspect.md#limits-and-follow-ups).
- `rename` requests an [LSP preview](rename.md) at the saved declaration.
  Astlynx converts the byte column to UTF-16 and checks that the provider
  edits that exact identifier. A successful preview leaves source files
  untouched. Review the plan before separately authorizing `apply ROOT TOKEN`.
  Only the preview token works with `apply`.

## MCP

Send these arguments to the `astlynx` tool in separate requests, substituting
your root and returned handle. The CLI and MCP bridge share handles when
they use the same daemon.

```json
{"op":"definitions","root":"/work/app","name":"persist","save_result":true}
{"op":"expand","root":"/work/app","handle":"R7de140a19233beef","item":2}
{"op":"impact","root":"/work/app","handle":"R7de140a19233beef","item":2}
{"op":"rename","root":"/work/app","handle":"R7de140a19233beef","item":2,"new_name":"persistUser"}
```

## Lifetime and freshness

The daemon keeps up to 64 pages across roots, evicting the oldest first.
A page expires ten minutes after creation. Each encoded declaration list
is limited to 128 KiB. Reduce `--limit` if a page is too large. Handles
are scoped to the canonical project root and disappear on `clean ROOT` or
daemon restart.

Saving and reusing a handle both rescan and hash indexed sources. If the
workspace generation differs, repeat the search. This includes changes in
other indexed files, resolver configuration or the Git baseline. Normal
index exclusions and skipped files still apply. Bun lockfiles (bun.lock and
bun.lockb) participate in the project configuration fingerprint. Changes
only inside excluded dependency directories such as node_modules do not
invalidate a saved declaration. A handle does not cache library contents
or an LSP binding. After changing installed dependencies in place, repeat
the search and review a fresh preview. Handles cannot be combined
with `--watch`, `--changed` or another target. Names at the parser's
180-character limit may be truncated and cannot drive impact or rename.
