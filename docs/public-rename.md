# Public TypeScript rename benchmark

Use [public_rename.py](../scripts/public_rename.py) to compare four workflows on the same frozen tasks. It uses the [public attempt adapter and subscription CLI sessions](agent-benchmark.md). This experiment is separate from the synthetic benchmark.

| Mode | What the model can do | Decision budget |
| --- | --- | --- |
| `rg` | Search literal identifiers with ripgrep, read windows, edit individual identifiers, submit | 12 |
| `agent` | Use Astlynx Agent `find --task rename`, definitions, references, callers or impact, with the same reads, edits and submission | 12 |
| `native` | Request a [symbol preview](rename.md), inspect the plan, approve or decline | 2 |
| `hybrid` (opt-in) | Review the native plan, investigate, decline, preview explicit sites, approve only the latest plan | 12 |

Manual searches see the initial snapshot. Reads show the in-memory edits and up to ten lines on either side. Each edit changes one whole identifier on a 1-based line. Searches and reads are capped at 24,000 characters. Both manual conditions use the same cap and edit rules and permit one protocol correction within the 12 turns. Native uses a strict two-turn cap without correction. Native preview always uses the real CLI and language server. The first decision must be `["preview",name,origin]`. The harness supplies the requested replacement and `--preview --from`, retains the local token and sends the plan without that token. An oversized plan fails closed. Only a separate `["apply"]` authorizes that exact token once. Native `["done",[]]` declines. There is no model request after apply, fallback edit, replay or automatic retry.

All four modes use [protocol 5](agent-benchmark.md#protocol-5). The CLI may surround a single command line with brief prose and an optional code fence. For example, after a hybrid evidence check the following reply approves the pending plan.

```text
The declaration and both calls match the preview.
ACTION: apply
```

A reply containing only `["apply"]` also works. With prose, explicit approval requires `ACTION: apply` or `ACTION: ["apply"]`. The marker may also appear alone on the line above its command. A sentence mentioning that command, a quoted example or two commands cannot approve a plan. The harness counts extracted commands in `extracted_turns` and excludes those attempts from strict successes. The turn limits, verification and correction budgets still apply. Compare protocol 5 runs separately from earlier results.

## Manual completion

Since protocol 4, oracle-assisted early stopping is enabled for `rg` and `agent` by default. After each successful edit, the driver checks that the worker checkout is clean and that the entire overlay matches the frozen file set and bytes. A match ends the attempt without asking for `done`, even on turn 12. Partial changes and extra edits keep the loop running. The model receives no sites, counts or hints from the verifier. The last tool result counts toward output size, and usage includes only actual requests. A separate final check remains mandatory. This rule cannot approve a plan or recover a failed action.

For the earlier submission requirement, add `--no-auto-complete` to either command or pass `auto_complete=False` to `run_job`. Keep these runs separate. Early stopping can omit further searches, an incorrect follow-up edit or a missing submission. It also adds local Git checks to elapsed time. The resulting success rates and token totals measure a workflow with access to the oracle. They cannot establish whether a model independently recognized completion or how much a search tool alone saved.

## Hybrid decisions

Select `--mode hybrid` or pass `"hybrid"` as the existing `mode` argument to `run_job`. The [hybrid workflow](rename.md#hybrid-review) uses the real CLI for both previews and apply. The model never receives a token. The first decision must be the same symbol preview as native. Further decisions can include the following.

* `["evidence"]` requests Astlynx definitions and `references --cross-check` with a 30-row limit per query. It shows scoped source excerpts and candidate locations, including possible misses. Counts reflect the bounded search and can include out-of-scope matches. Paths and excerpts are restricted to approved sources. The driver converts confirmed spellings from byte columns to UTF-16. A null column needs source inspection. `["read",file,line]` shows an approved source window. Both actions leave the pending plan unchanged.
* `["decline"]` revokes the current plan and allows further investigation. A rejected or unavailable native preview also permits recovery. `["done",[]]` ends the attempt without approval.
* `["sites",[["src/orders.ts",1,17],["src/caller.ts",1,9],["src/caller.ts",2,1]]]` requests a new preview of exactly these sites. Include every intended edit, using original 1-based lines and UTF-16 columns. The driver fixes the spelling pair and checks eligible paths, the origin file, echoed edits, counts and grouped locations. The CLI validates the identifiers. An unsuccessful replacement leaves no approvable plan. Explicit previews always use JSON. The preview format option controls the native step.
* `["apply"]` approves only the last complete preview and ends the attempt immediately. After a verified apply the public adapter calls the answer verifier with `["apply"]` and independently checks the final bytes. All decisions count toward the limit of 12. Neither planned workflow retries malformed commands in general.

With a pending hybrid plan, a single unmarked `["apply"]` line surrounded by prose is ambiguous. It never authorizes a write. If a decision remains, the harness asks the model once to clarify. The model may decline, continue investigating or send a fresh explicit approval. The previous response is never dispatched. This does not extend the 12-decision cap or grant a native retry. No clarification is available before preview, after revocation or for conflicting commands.

The config records the `hybrid_approval_clarifications` limit. Each attempt and summary records `approval_clarifications` separately from general corrections. The original turn remains an `unmarked_approval` action error. Both responses count toward tokens, cost and decisions, and the attempt cannot earn strict credit. Compare matched runs with the same clarification policy.

## Inputs and trust boundary

Supply clean local public Git checkouts of Angular and VS Code with complete trees. Select each repository separately by its exact lowercase 40-digit commit. Review the snapshots and external manifest before allowing source to reach a provider. The driver verifies local pins and cleanliness. The caller establishes public provenance and semantic ground truth. Use only trusted binaries and public data in an isolated environment. The harness limits actions and subprocess environments but provides no OS sandbox.

The external UTF-8 JSON array follows the previous public task schema. For example, a small fixture record looks like this.

```json
{"repo":"angular","task":"rename","name":"archive","new":"persist",
 "origin":"src/orders.ts","line":1,"scope":["src/"],
 "sites":["src/orders.ts:1","src/caller.ts:1","src/caller.ts:2"]}
```

Include at least ten unique rename symbols per selected repository (`angular` or `vscode`). Other tasks and auxiliary fields are ignored. Verify each site independently using TypeScript symbol identity and source inspection. Include the declaration, imports and uses, exclude aliases that keep their local spelling, and choose tasks that fit the manual budget. Use case-sensitive directory prefixes ending in `/` and tracked regular `.ts` files. Each site must identify exactly one occurrence on its line. Freeze both the manifest and repository commits before running. Only the name, replacement, origin file and scope appear in the task text. The sites and declaration line remain private to scoring.

The model only sees search rows and direct reads from eligible tracked TypeScript files inside the task scope. The local index still covers the full checkout. The driver excludes links, common generated and credential paths, binary files and recognizable secret markers. These checks supplement manual review of the public tree. A native plan with any out-of-scope file is rejected before approval.

The worker makes a temporary full checkout from the local pinned Git objects, with links checked out as inert text, under a private directory outside the input. It never edits the input checkout. Keep the input available and unchanged throughout the run. Each worker owns a separate Astlynx daemon, home and warm index. Reuse it serially across jobs. A fresh overlay and provider session are created per attempt. The driver checks Git status including ignored and untracked files, compares target bytes against the original before and after each job and restores tracked modifications only in its temporary checkout. Stop using a worker after a cleanup error.

## Run

Use Python 3.11+, Git, ripgrep, Node 24, TypeScript 5.9.3 and typescript-language-server 6.1.0 on PATH. Record tool and provider CLI versions alongside the output. Build the pinned Astlynx revision and check the offline fixture with real tools and scripted decisions.

```sh
cargo build --locked --release
TEST_BIN="$PWD/target/release/astlynx" python3 -m unittest discover -s scripts -p 'test_public_rename.py'
state=$(mktemp -d /tmp/ar.XXXXXX)
python3 scripts/public_rename.py cases.json angular "$ANGULAR" "$ANGULAR_SHA" --state "$state"
python3 scripts/public_rename.py cases.json vscode "$VSCODE" "$VSCODE_SHA" --state "$state"
```

Without `--live` the driver validates all selected cases and prints the configuration without contacting a model. Use short state paths for Unix sockets. The default private memory budget is 8192 MiB per worker, adjustable with `--mib`. The default preview is JSON. Use `--preview-format agent` with a binary supporting compact rename and set `TEST_FORMAT=agent` for the corresponding fixture. Keep formats separate. Apply always requests JSON verification.

The following **consumes subscription quota**. Authenticate the selected CLIs first. By default the seeded schedule shuffles `rg`, `agent` and `native` and both providers within each trial, then advances to the next trial. Repeat `--mode` to select a comparison, for example `--mode native --mode hybrid`. Options include `--provider codex` or `--provider claude` and `--trials 1` through `5` (default 5). Requests use `gpt-6.3-astra` and `sonnet` at low effort. CLI aliases, cache state and model responses can vary. Preserve the observed model identifiers.

```sh
python3 scripts/public_rename.py cases.json angular "$ANGULAR" "$ANGULAR_SHA" \
  --state "$state" --live > angular.jsonl
python3 scripts/public_rename.py cases.json vscode "$VSCODE" "$VSCODE_SHA" \
  --state "$state" --live > vscode.jsonl
```

For a caller-managed schedule, put `scripts` on `PYTHONPATH`. A single call can omit `snapshot` to allocate its own worker. This API also requires explicit live opt-in.

```python
from public_rename import manifest, run_job, worker

cases = manifest(manifest_path.read_bytes(), "vscode")
with worker(root, sha, binary, state) as snapshot:
    row = run_job(cases[0], root, sha, "native", "codex", 1, binary, state,
                  live=True, preview_format="agent", snapshot=snapshot)
```

## Interpretation

JSONL starts with the commit, model options, seed and SHA-256 fingerprints of scripts, binary and manifest. Match attempts by repository, commit, case, provider and trial. Report all attempts including failures. Keep interrupted rows and missing counters explicit. The command flushes each attempt before stopping on infrastructure errors or missing total usage.

* `auto_complete` records the requested policy in the config and its applicability on each attempt. `manual_completion` records `auto`, `explicit` or null. Summaries count these stops as `auto_completions` and `explicit_completions` independently of final success.
* `model_completed` and the summary's `completed` count only valid manual submissions or approvals in native and hybrid modes, independent of write success. An automatic stop has no `answer`, leaves `model_completed` false and earns no strict credit. Manual `["done",[]]` is the strict submission. A nonempty string list is advisory and fails strict scoring.
* `apply_verified` requires a successful CLI exit, nonempty changed list and explicit positive verification with no failed files. `files_exact` independently checks the changed set and full expected bytes, even after a failure or a missing submission.
* `status=pass` requires exact bytes and either a valid submission or an automatic manual stop. Native and hybrid attempts also require an approved, verified apply. A terminal native preview rejection or an unverifiable apply counts as `workflow_failure` and does not interrupt the remaining schedule after successful cleanup. For the native control, the underlying public loop reports `loop_status=turn_limit` after two non-submission actions. Only the precise preview and approval sequence with verified apply can complete that way. `strict` additionally checks response formatting.
* Summaries separate provider and mode. Use `tokens_per_success_including_failures` for aggregate observed token spend divided by verified successes. Unknown counters stay null. Tool sizes and estimates are separate from provider usage. The terminal apply report counts toward tool output bytes even though there is no further model request. Offline fixtures establish protocol behavior only.
