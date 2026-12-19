# Verified agent benchmark

Measure a model's entire sequence of searches, reads and edits through a final checked answer. This complements the retrieval checks in [benchmarks.md](benchmarks.md). There are no live model results or tool recommendations here.

## Run offline

Use Python 3.10+ on macOS or Linux. The unit tests need only the standard library. The default replay also needs ripgrep on PATH. It issues real searches and follows scripted decisions with known answers. A replay pass checks the harness and tool transport. It says nothing about model quality or search recall.

```sh
python3 scripts/test_agent_benchmark.py
python3 scripts/agent_benchmark.py > replay.jsonl
```

For the five baseline regimes build Astlynx and put `agent-lsp`, Node, TypeScript and `typescript-language-server` on PATH. The adapter uses the stdio MCP interface and root-specific broker shutdown of agent-lsp 0.28.0. The offline smoke setup used Node 24, TypeScript 5.9.3 and typescript-language-server 6.1.0.

```sh
cargo build --release --locked
python3 scripts/agent_benchmark.py --regime rg agent-lsp astlynx free astlynx-first > baseline.jsonl
```

Use `--binary PATH` for another build. With the optional context and route features available, run these additional replays before considering live comparisons.

```sh
python3 scripts/agent_benchmark.py --regime astlynx --task references impact rename \
  --context plain 0 2 > context.jsonl
python3 scripts/agent_benchmark.py --regime adaptive > adaptive.jsonl
```

The context axis changes Astlynx references, callers and impact only. Plain omits the flag, 0 requests the matching line, and 2 requests two lines on each side. Definitions and routing retain their original format. A separate disposable probe checks for the expected source line and nearby declaration in references output. Older binaries may silently ignore trailing arguments. An unsupported comparison fails preflight. Run rg and agent-lsp baselines separately from context experiments. Inspect the call trace to see whether a model actually used a context-bearing query.

## Protocol 5

Each attempt starts a new conversation and a private TypeScript fixture with its own home, index and broker. The order function has either a unique declaration (`archiveOrder`) or a name shared with a theme function (`save`). Both include an aliased import, a comment and a string. The same fixture and task prompt apply to every provider and regime within a naming condition.

| Task | Independent check |
| --- | --- |
| locate | Exact declaration site |
| references | Both direct call sites, including the alias, excluding imports |
| impact | Both direct sites and both upstream call sites |
| rename | Exact bytes in all five files after changing the export, two imports and one unaliased call to `persistOrder` |

Location lists use unique 1-based file and line pairs in any order. Extra or missing sites, duplicates and edits on read-only tasks fail. Rename must preserve the alias, homonyms and text. The verifier never executes generated source. It deliberately rejects even equivalent formatting changes.

### Task correctness and response format

Send one command per turn. The first element of the array names the operation. Each row below shows a separate command.

| Intent | Command |
| --- | --- |
| Read a synthetic file | `["read","orders.ts"]` |
| Edit one identifier in manual mode | `["edit","orders.ts",2,"archiveOrder","persistOrder"]` |
| Submit one site | `["done",["orders.ts:2"]]` |
| Finish a manual rename | `["done",[]]` |

The API still requires the whole response to decode as one JSON value. Both transports accept surrounding whitespace. A single leading byte order mark (`bom_turns`), a Markdown code block with an optional JSON language tag or a stray closing fence (`fenced_turns`) can pass the task but lose strict credit.

With **Claude and Codex CLI** sessions, protocol 5 also accepts brief prose around one complete command on its own line. The line may start with `ACTION:` and may be enclosed in a plain or JSON code fence. For example, this reply uses one turn and one read.

```text
I'll check the declaration first.
ACTION: ["read","orders.ts"]
```

For operations without arguments, the CLI also accepts `ACTION: evidence`, `ACTION: decline` and `ACTION: apply` on separate turns. The `ACTION:` marker may appear alone on the line above its command. A second marker or command still makes the turn invalid. When including prose with approval, use the explicit marker (`ACTION: apply` or `ACTION: ["apply"]`). An isolated `["apply"]` still works. A standalone array mentioned as part of a discussion cannot grant write approval without the marker.

The harness parses the entire command line and applies the same argument and tool checks. Keep square brackets, braces, example labels and extra command markers out of the explanation. Inline mentions, quoted commands, broken wrappers and multiple or nested actions cannot authorize a tool call. Lists of sites inside a valid command remain valid. The harness never combines provider messages or infers approval from prose.

The [public hybrid rename driver](public-rename.md#hybrid-decisions) may ask once for a fresh decision after an unmarked approval in prose. This uses a remaining turn and never applies the ambiguous command. Other drivers retain their existing budgets.

Attempt and summary rows count commands extracted from surrounding text or an `ACTION:` prefix in `extracted_turns`. A successful extraction costs no correction and loses strict credit. A fenced command with prose increments both counters. A fence alone only increments `fenced_turns`. Usage and history estimates include the full reply.

By default, Claude and Codex each get **one correction per attempt** on either transport. Set `--action-corrections 0` to stop at the first malformed decision. A completed text response with invalid JSON or a wrong action shape consumes a turn. If budget remains, the harness explains the rejection and requests one replacement action in the same conversation. Both requests count toward `--turns`, usage, cost and visible history. The harness never repeats an earlier tool call. Dispatch, permission checks, provider errors, incomplete responses, verification and wrong answers cannot trigger correction. A second malformed decision or one on the last turn ends the attempt with `invalid_response` (decode) or `invalid_action` (shape).

### Local diagnostics

Every attempt includes `action_errors`, even after recovery. Entries give the 1-based turn, UTF-8 byte count, stage (`decode` or `shape`), cause and JSON line and column when available. Examples include `trailing_data`, `expected_array`, `nested_actions` and `expected_site_list`. Terminal errors include `error_stage` and `error` on the attempt. A failed dispatch occupies one `["<failed>"]` slot in `calls` to avoid exposing rejected arguments.

Raw malformed replies are discarded by default. For synthetic or explicitly selected public fixtures only, add `--malformed-dir target/private-actions` to the live run. Choose a trusted, private local directory outside the measured source. Each rejected text response gets a new mode-0600 file of at most 4,096 UTF-8 bytes after masking, at most two files per attempt. Its random basename and `truncated` flag appear in the error entry. Write failures set `log_error` and leave scoring unchanged. Provider envelopes, stderr and tool output are excluded. Masking covers common credential patterns and secret environment values on a best-effort basis. A reply can still contain sensitive text. Keep these files local, never upload them with results and delete them after inspection.

### Scoring

Manual rename in `rg` and `astlynx` (public `agent`) defaults to **oracle-assisted early stopping**. Other regimes still require an explicit submission. After each successful `edit`, the harness compares the entire fixture with the expected snapshot, including the five source files, unchanged TypeScript config and file set. The first exact match ends the loop even on the last allowed turn. No sites, progress counts or verification diagnostics go to the model. The final edit result contributes to tool output size. There is no extra request, token estimate for a future turn or synthetic `answer`. The harness independently rechecks the final snapshot after the session closes. A failed edit or session cannot earn a pass through this check. The `files_exact` diagnostic also covers failed attempts and is null if verification fails.

Use `--no-auto-complete` to require an explicit submission as in protocol 3. Both settings use the same prompts. The config records the requested `auto_complete` setting and each attempt records whether it applied. Manual attempts report `manual_completion` as `auto` for an oracle stop, `explicit` for an accepted `done` action or null for neither. Summary counts `auto_completions` and `explicit_completions` describe these events even if final verification fails. Only an explicit `["done",[]]` can earn strict manual credit. A nonempty list of strings sets `rename_report_mismatch`. An automatic pass has `strict=false` because the model never submitted a report.

Early stopping measures time and usage to first exact match with verifier assistance. It can prevent later mistakes and omit searches or decisions the model would have made. Checks also add local elapsed time. Run the explicit condition separately to measure whether a model recognizes completion. Keep the two conditions separate within each protocol version. Their difference cannot establish tool speedup or predict autonomous success.

The summary reports `pass_at_1` for task success and `strict_pass_at_1` for passes that used bare JSON throughout, required no correction and supplied the required rename payload. It also reports total `corrections` and `malformed_turns`. `exact_renames` counts exact file outcomes regardless of submission. `rename_report_mismatches` counts submitted rename payloads differing from the empty list. Keep protocol versions separate when comparing results. Strict scoring on new turns cannot reproduce a run that would have stopped earlier.

### Tool access

All regimes allow the same full-file numbered read. Manual rename tasks allow single-line identifier replacement on fixture files. The agent sends one JSON array per turn. For example, `["read","orders.ts"]` returns the file and `["done",["orders.ts:2"]]` submits a location. Each nonterminal action result becomes the next user message. The harness enforces these navigation permissions.

| Regime | Navigation |
| --- | --- |
| rg | Fixed-string identifier search over the source files |
| agent-lsp | find_symbol, find_references, go_to_definition |
| astlynx | definitions, references, callers, impact as JSON |
| free | Any of the three families |
| astlynx-first | Require an Astlynx search before other navigation or completion, then free choice |
| adaptive | Require `astlynx route ROOT NAME --task TASK --json` once as the first search, then free choice informed by its output |

Astlynx-first and adaptive require their initial search before any read, edit or submission. Routing uses the original target and one of locate, references, impact or rename. Its recommendation is advisory. The default manual mode denies native rename. All modes deny arbitrary file paths, shell commands, provider tools and arbitrary MCP calls. Only trusted local binaries should be on PATH. Tool processes receive a minimal environment without provider credentials. The harness does not provide an OS sandbox.

Cold starts initialize tools on demand. Warm starts issue one unmeasured target search in each available family (rg, definitions, find_symbol) before the first turn and discard the results. The LSP session opens entry.ts on initialization and closes after an edit so future queries see disk state. Each attempt stops its private daemons. Warm means one prior query. Neither complete indexing nor an OS disk cache state is guaranteed. Provider prompt caches are independent of this axis.

### Compare manual and native rename

Use matched conditions with a configured TypeScript language server. These examples replay five independent trials per naming condition without calling a model.

```sh
for mode in manual native; do
  python3 scripts/agent_benchmark.py --regime astlynx --task rename --start cold \
    --rename-mode "$mode" --trials 5 > "rename-$mode.jsonl"
done
```

Native mode tests the disposable Astlynx fixture in two actions. Try the following replay with a two-turn limit.

```sh
python3 scripts/agent_benchmark.py --regime astlynx --task rename --rename-mode native --turns 2
```

1. `["preview","save","orders.ts"]` selects the order function by name and declaration file. The harness fixes the replacement to `persistOrder` and returns the [preview](rename.md) without its token. The unique case uses `archiveOrder`. The older positional preview remains available.
2. After reviewing the sites and warnings, `["apply"]` approves the latest preview once. This ends the attempt. The harness records the final tool output size and checks the verification report. A pass requires both `apply_verified: true` and `files_exact: true` against the independent five-file oracle. Manual edits and `done` cannot complete a native attempt.

A separate preflight on another fixture checks preview availability. The measured replay makes two tool calls and zero explicit file reads. Compare this condition separately from manual runs and older positional replays that required a submission. Neither mode gives a model access to a provider's own editing tools.

## Opt in to live decisions

Use a dedicated benchmark login and a trusted machine. Network decisions require `--live`, a provider and a model. They send the task and tool results to that provider and can consume quota or incur charges. Use only generated fixtures or explicitly selected public snapshots. Never send private code, local configuration or credentials in a prompt or tool result.

```sh
# Authorized subscription runs only. Set both model IDs first.
set -- --live --transport cli --regime rg astlynx --task references impact \
  --start cold --naming ambiguous --trials 5 --turns 12 --seed 11
python3 scripts/agent_benchmark.py --provider codex --model "$CODEX_MODEL" "$@" > codex.jsonl
python3 scripts/agent_benchmark.py --provider claude --model "$CLAUDE_MODEL" "$@" > claude.jsonl
```

Each example schedules 20 attempts with up to 240 decisions. One CLI process handles the entire conversation for an attempt. The harness sends the task and then each new tool result or correction over stdin. The provider can still process the growing context on each turn. The next attempt gets a new process and session. CLI-internal retries and caching are outside the harness’s control. An unrecovered malformed response, denied action, wrong answer, exhausted turn budget or infrastructure error fails the attempt. Infrastructure errors, cleanup errors and failed replays also produce a nonzero process exit.

* Codex uses an ephemeral, read-only `codex app-server` thread over stdio with approvals set to never. The temporary Codex home links only the CLI's file-based `auth.json` login from `CODEX_HOME` (default `~/.codex`). It requires a ChatGPT account. Shell, web search, hooks, plugins, memories and multi-agent features are disabled. The adapter rejects tool items and server requests.
* Claude uses `claude -p` with streaming JSON, safe and restricted modes, an empty tools list, strict MCP configuration, no slash commands and no session persistence. It passes `USER` alongside `HOME` and `PATH` for macOS subscription lookup, checks for a claude.ai login and rejects unexpected tools, permission denials, extra turns and session changes.
* Both run with low effort in an empty temporary working directory without API key environment variables. The harness discards stderr. Managed host policies may still apply. The local protocol checks used Codex CLI 0.178.0 and Claude Code 2.1.350 with simulated responses. Pin CLI versions and check compatibility before comparing results.
* The original `--transport api` option remains the default for live providers. It uses the [OpenAI Responses API](https://developers.openai.com/api/reference/resources/responses/methods/create) or [Anthropic Messages API](https://platform.claude.com/docs/en/api/messages/create), requires `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` and sends the full conversation on each request with a 4,096-token output cap. Keep API and subscription runs separate.

## Reuse the Python adapter on public cases

Put `scripts` on `PYTHONPATH`. The built-in command always generates synthetic data. A separate driver can call `public_attempt` once per case, regime and trial. The caller must explicitly select a public repository and pinned revision, validate a clean snapshot against them, and restrict all reads and searches to approved public files. These labels record the caller's selection. The adapter cannot establish public visibility. Reject symlinks, secrets, generated files, private dependencies and paths outside the snapshot. Never run source from the snapshot. Use a fresh overlay or disposable copy for edits. Never apply the synthetic rename implementation to a real checkout.

```python
import agent_benchmark as bench

# argv comes from the operator, including --live, --transport cli,
# --provider, --model and --trials 5. The driver supplies the case and tools.
args = bench.parse(argv)
rows = []
for trial in range(1, args.trials + 1):
    with open_case(case) as tools:
        row = bench.public_attempt(
            tools, args, public_repo=case.repo, commit=case.sha, case_id=case.id,
            trial=trial, start="warm", task_prompt=case.prompt,
            verifier=tools.verify, exact=tools.exact if tools.task == "rename" else None,
        )
        rows.append(row)
summary = bench.summarize(rows)
```

`open_case` is the driver's context manager. It owns setup and cleanup. Provide a `benchmark_tools.Tools` subclass or equivalent with `root`, `name`, `task`, `regime`, `context`, `first` (pending mandatory search or None), `rename_mode` for rename tasks, `warm()` and `invoke(op, *params) -> str`. Enforce allowed actions and cap returned text there. Use a stable case ID, an `owner/repo` label and a 40-character lowercase commit SHA. The verifier takes `(root, name, task, answer)` and returns a boolean. For rename, `exact()` independently checks all final bytes even without a submission. An explicit submission must pass both checks. Include the action syntax and scope in the prompt. The harness appends the common single-array rule and submission examples. Public drivers own their tool signatures, including windowed reads such as `["read","src/example.ts",7]`. Only the outer action shape and `done` payload are checked before dispatch for public cases. A driver exception is terminal even if no edit was made.

The public adapter defaults to explicit submission. Pass `allow_auto_complete=True` to `public_attempt` only for manual `rg` or `astlynx` tasks where `exact()` alone can certify completion and repeated checks have no side effects. An automatic stop skips the answer verifier because no answer was submitted. The command-line opt-out still takes precedence.

Keep the returned `row["protocol"]` and `row["strict"]`. Recomputing strict credit from fences and rename reports alone would count extracted commands, recovered turns and automatic stops. Drivers using a custom argument namespace can supply `action_corrections` (0 or 1, default 1) and `malformed_dir` (default None). Record the protocol version, completion policy and correction budget for matched comparisons.

For a custom loop, `benchmark_session.session(provider, model, live=True)` is a context manager for one CLI attempt. Only enter it after checking the operator's live opt-in and dataset. Call the yielded function as `decide(new_text, record, rates)` with a fresh `record = benchmark_providers.usage(provider, {})` and optional rates (pass `None` if unknown). It updates the record and returns raw decision text. Keep the record on failure. The low-level `bench.decode_action(raw)` still returns `(value, fenced)`. It only decodes JSON. Use `public_attempt` for shape validation, diagnostics, corrections and scoring.

For comparisons use at least ten distinct cases **per repository** and at least five independent trials per case and condition. The default one trial is a smoke check. Vary symbols and task types. Pin oracles before running, shuffle matched jobs with a recorded seed and flush each attempt to JSONL. Record revisions, machine, versions, requested and reported models, limits, warm-up, truncation, rates and seed. Compare like conditions per case and report the full distribution of outcomes. Repetition measures variation on a task. It does not increase the number of distinct tasks.

## Read the JSONL

* The config row records the protocol and requested options. Attempt rows include the trial, conditions, status, submitted answer when available, ordered actions and provider usage. Summary rows group by task, regime, naming, start and context. `pass_at_1` divides verified passes by all attempts. Inspect `statuses` for infrastructure failures.
* `all_attempts` and `successful_attempts` sum provider usage. `tokens_per_success` averages passes alone. **`per_success_including_failures` divides the full spend by verified passes**, including failed attempts in the numerator. It covers model and cache tokens, cost, tool bytes and estimates, reads, calls and elapsed time. Its `total_tokens` equals `tokens_per_success_including_failures`. Ratios are null without a pass.
* Input includes cached tokens. Claude input sums base input, cache reads and creation. `uncached_input_tokens` subtracts cache reads from inclusive input and includes writes. Reasoning tokens, when reported, are a subset of output. Keep cache and reasoning breakdowns separate from totals. Missing counters propagate null through dependent totals, including interrupted requests. Known per-turn usage remains available. Interrupted Codex turns retain provisional counters under `observed_usage` only. A live attempt failing before any decision contributes zero model usage. Replay has no provider usage.
* `tool_outputs` records each completed result after truncation or empty-result substitution, including a final result at the turn limit. `tool_output_bytes` sums UTF-8 bytes. `tool_output_tokens_estimate` sums bytes divided by four, rounded up per result. The same heuristic applies to the initial prompt and to each request's visible history, including prior assistant actions. `overhead_tokens_estimate` subtracts summed visible history estimates from reported inclusive input. It mixes hidden instructions, framing, history management and estimation error and can be negative. Never add these estimates to provider counters or interpret them as billed usage.
* `cost_usd` uses reported usage cost when present. For the Claude CLI, consecutive session cost counters are differenced to avoid double counting. Optional `--rates INPUT READ WRITE OUTPUT` supplies effective USD per million tokens for ordinary input, cache reads, cache writes and output. With unreported writes, equal input and write rates allow calculation if inclusive input and reads are known. Estimates omit pricing tiers, credits and ancillary fees. Subscription charges cannot be inferred from API prices. Leave rates unset when unknown.
* `reads` counts completed explicit file reads, including repeats. `tool_calls` counts attempted actions excluding done. Internal indexing, warm-up, verification and file access inside tools do not count as reads. `model_calls` counts attempted decisions, including failed requests. `elapsed_ms` covers the decision loop, CLI startup and shutdown, lazy tool startup and verification, excluding fixture setup, warm-up and final tool cleanup.

The small closed corpus isolates naming and presentation effects. A model can solve it by reading every file. Avoid extrapolating its results to larger repositories, other languages, native coding agents or production workloads.
