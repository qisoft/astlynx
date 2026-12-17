# Verified agent benchmark

Measure a model's entire sequence of searches, reads and manual edits through a final checked answer. This complements the retrieval checks in [benchmarks.md](benchmarks.md). There are no live model results or tool recommendations here.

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

## Protocol

Each attempt starts a new conversation and a private TypeScript fixture with its own home, index and broker. The order function has either a unique declaration (`archiveOrder`) or a name shared with a theme function (`save`). Both include an aliased import, a comment and a string. The same fixture and task prompt apply to every provider and regime within a naming condition.

| Task | Independent check |
| --- | --- |
| locate | Exact declaration site |
| references | Both direct call sites, including the alias, excluding imports |
| impact | Both direct sites and both upstream call sites |
| rename | Exact bytes in all five files after changing the export, two imports and one unaliased call to `persistOrder` |

Location lists use unique 1-based file and line pairs in any order. Extra or missing sites, duplicates and edits on read-only tasks fail. Rename must preserve the alias, homonyms and text. The verifier never executes generated source. It deliberately rejects even equivalent formatting changes.

All regimes allow the same full-file numbered read. Only rename tasks allow single-line identifier replacement on fixture files. The agent sends one JSON array per turn. For example, `["read","orders.ts"]` returns the file and `["done",["orders.ts:2"]]` submits a location. Each action result becomes the next user message. The harness enforces these navigation permissions.

| Regime | Navigation |
| --- | --- |
| rg | Fixed-string identifier search over the source files |
| agent-lsp | find_symbol, find_references, go_to_definition |
| astlynx | definitions, references, callers, impact as JSON |
| free | Any of the three families |
| astlynx-first | Require an Astlynx search before other navigation or completion, then free choice |
| adaptive | Require `astlynx route ROOT NAME --task TASK --json` once as the first search, then free choice informed by its output |

Astlynx-first and adaptive require their initial search before any read, edit or submission. Routing uses the original target and one of locate, references, impact or rename. Its recommendation is advisory. No regime allows native rename, arbitrary file paths, shell commands, provider tools or arbitrary MCP calls. Only trusted local binaries should be on PATH. Tool processes receive a minimal environment without provider credentials. The harness does not provide an OS sandbox.

Cold starts initialize tools on demand. Warm starts issue one unmeasured target search in each available family (rg, definitions, find_symbol) before the first turn and discard the results. The LSP session opens entry.ts on initialization and closes after an edit so future queries see disk state. Each attempt stops its private daemons. Warm means one prior query. Neither complete indexing nor an OS disk cache state is guaranteed. Provider prompt caches are independent of this axis.

## Opt in to a paid run

The adapters use the [OpenAI Responses API](https://developers.openai.com/api/reference/resources/responses/methods/create) with a user-selected Codex model and the [Anthropic Messages API](https://platform.claude.com/docs/en/api/messages/create) with a Claude model. They measure the same custom loop, without the provider CLIs' native prompts, permissions or tooling. Network requests require an explicit provider, `--live`, `--model` and the corresponding environment variable (`OPENAI_API_KEY` or `ANTHROPIC_API_KEY`). Supply credentials through your environment and set CODEX_MODEL and CLAUDE_MODEL to pinned API model IDs. Live runs send synthetic code, tool output and conversation history to the selected provider and can incur charges.

```sh
# Paid examples. Run only with an authorized budget and a route-capable build.
set -- --regime rg agent-lsp astlynx free astlynx-first adaptive --seed 11 --trials 1 --turns 20
python3 scripts/agent_benchmark.py --live --provider codex --model "$CODEX_MODEL" "$@" > codex.jsonl
python3 scripts/agent_benchmark.py --live --provider claude --model "$CLAUDE_MODEL" "$@" > claude.jsonl
```

The examples schedule 96 independent attempts per provider, up to 1,920 requests each. Narrow the matrix with `--task rename --naming ambiguous --start cold` or reduce the regimes before a pilot. Each request caps output at 4,096 tokens. There are no automated retries. A malformed response, denied action, wrong answer, exhausted turn budget or infrastructure error fails that attempt. Infrastructure errors, cleanup errors and failed replays also produce a nonzero process exit.

Record the Git revision, exact binary and tool versions, machine, model IDs, pricing assumptions and JSONL files together. Use identical arguments across providers. The seed shuffles the Cartesian product in a reproducible order within a Python version. It does not fix model sampling, network delays, service load or cache hits. Repeated trials start fresh and count independently toward pass@1.

## Read the JSONL

* The config row records the protocol and requested options. Attempt rows include the task, trial, conditions, status, submitted answer when available, ordered tool actions and per-request provider usage. The script flushes each attempt immediately.
* Summary rows group by regime, naming, start and context across selected tasks and trials. Use the attempt records or select one task for task-specific comparisons. `pass_at_1` divides verified passes by all attempts. Inspect `statuses` for infrastructure failures before comparing runs.
* `successful_attempts` and `all_attempts` sum usage separately. `tokens_per_success` is the mean over passes. `tokens_per_success_including_failures` divides the full spend by the number of passes. Both ratios are null without a pass.
* Input includes cached tokens. OpenAI reports inclusive input. For Claude the harness adds reported base input, cache reads and cache creation. Output uses the reported completion counter. Missing counters propagate null through dependent totals, including interrupted requests. Known per-turn usage remains available. A live attempt that fails before its first model request contributes zero tokens and cost. Replay has no token or price data. No byte or character estimates are used.
* `cost_usd` uses reported usage cost when present. Optional `--rates INPUT READ WRITE OUTPUT` supplies effective USD per million tokens for ordinary input, cache reads, cache writes and output. With unreported writes, equal input and write rates allow calculation if inclusive input and reads are known. Estimates omit pricing tiers, credits and ancillary fees. Leave rates unset when unknown.
* `reads` counts completed explicit file reads, including repeats. `tool_calls` counts attempted actions excluding done. Internal indexing, warm-up, verification and file access inside tools do not count as reads. `model_calls` includes failed requests. Wall time in `elapsed_ms` covers the decision loop through verification, including lazy startup, excluding setup, warm-up and final cleanup.

The small closed corpus isolates naming and presentation effects. A model can solve it by reading every file. Avoid extrapolating its results to larger repositories, other languages, native coding agents or production workloads.
