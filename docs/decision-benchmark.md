# Decision benchmark

This benchmark measures complete agent sessions on engineering decisions and edits with a verifiable outcome. It decides whether an inspect change is worth releasing. Protocol 1 was fixed before the engine changed. Criteria must not be relaxed after looking at results.

## Tasks

| Set | Tasks | Code | Use |
| --- | ---: | --- | --- |
| [dev.toml](../benchmarks/decisions/dev.toml) | 12 | a fixture project, p-queue, nanostores | tuning is allowed |
| [heldout.toml](../benchmarks/decisions/heldout.toml) | 16 | Hono, TanStack Query, VS Code | only for the confirmation run |

Tasks cover retry, caching, shared state across await, clocks, signature changes, removal and behavior changes. Public repositories are pinned by SHA in [decision_tasks.py](../scripts/decision_tasks.py). VS Code is limited to src/vs/base and src/vs/platform, 3,571 TypeScript files.

Every decision has an oracle that runs the project code. Every edit has hidden checks, a reference solution, and a proof that the checks fail on the original code. The author of the engine also wrote the tasks and has read the held-out code. The held-out set is therefore protected from tuning, but it is not an independent sample of engineering work.

```sh
python3 scripts/decision_tasks.py --corpora "$CORPORA" --tools "$TOOLS"
```

`$CORPORA` holds one checkout per project. `$TOOLS` is an npm prefix with esbuild, typescript 5.9.3 and typescript-language-server 6.1.0. Checks run bundled in a separate process with an empty environment. On macOS neither the bundler nor the process has network, and they read only the runtime, the working copy and their own temporary folder. Code that a model edited runs only there, and an import from outside of the project fails the build. The harness reads a random value from stdin and takes every platform function it needs before project code runs. A result counts only with that value and with every check exactly once. Checks and project code still share one process, because checks call project functions directly. The value protects against tampering with globals and output, not against a program that attacks the JavaScript engine. Other systems can validate the tasks, but refuse a live run with edits. Working copies hold the pinned tree, never local changes of the checkout.

## Arms

| Arm | Navigation next to rg and file reads |
| --- | --- |
| rg | none |
| rg-lsp | agent-lsp with typescript-language-server |
| published | released 0.10.3 without inspect |
| base | frozen inspect build, tree ea0c289a, SHA-256 00eb3a24… |
| new | candidate build |
| new-default, new-intent, new-select, new-full | candidate with one forced way to call inspect |
| base-unguided, new-unguided | no advice to start with inspect |

All arms share the task text, 14 replies, up to four actions per reply, ripgrep, numbered file reads, the edit action, model, effort and starting bytes. In base and new the model chooses inspect, its intent, fields and follow-up reads itself. Prompts name the same advice in both arms, which mirrors a project instruction to start with the index. A preflight showed that models otherwise read the named file and never call inspect. The unguided arms measure that case separately. A prompt may differ between base and new only by naming arguments that the base binary rejects, without advice or claims.

The model never sees expected answers, unsafe values, hidden checks or which arm it is in. The adapter owns every tool call. Native tools, MCP servers, project instructions and memories are disabled. Each attempt has a fresh provider session and a restored working copy. Indexing and language server start happen before the clock starts and are reported as warm-up.

## Outcomes

- pass. Every field is right, or every hidden check holds.
- unsafe. A wrong value that the task marks as dangerous, such as claiming that a repeated write happens once, or an edit that fails a check marked as safety.
- wrong. Any other wrong answer or failing check, including code that does not build.
- abstain. An explicit unknown without a wrong field, or no edit.
- turn_limit. No submission within the limit.
- infrastructure. A provider or tool process failed. The attempt is repeated at most twice. Its known tokens are reported separately. So is an attempt whose provider returned no counters.

Tokens are the provider's own counters. The total is all input including cache reads plus all output, summed over every attempt including failures, divided by passes. Source lines count every line that a reply delivers from reads, search hits and cards, so lines behind the 48 KiB cut or after the last reply do not count. Rows of callers, references and explain name places and excerpts. They count as tokens but not as source lines, in every arm. Repeated lines were already shown in the same session.

## Order and statistics

A block is one task, provider and trial. Its arms run back to back on one worker in random order. Blocks are shuffled within each trial. The seed is 20261221. Models are gpt-6.3-astra and claude-sonnet-5-5 at low effort. The journal is resumable and rejects a changed task, driver, binary, model, provider or seed. A run is complete when every requested attempt has a result.

The effect of a provider is the ratio of cost per success in new and base minus one. The combined effect is the unweighted mean of both providers. Absolute counters are never pooled. The 95% interval is a percentile bootstrap with 10,000 draws that resamples whole tasks with all their attempts. Pairs in which both arms passed are a secondary result.

## Release gate

The primary comparison is new against base with three trials per task on all 28 tasks. Every line must hold, both on all tasks and on the held-out tasks alone.

1. Combined total tokens per success fall by at least 20%.
2. The upper end of the 95% interval is below zero.
3. The change without cache reads is below zero.
4. Source lines per success fall.
5. For each provider passes are not fewer and unsafe outcomes are not more than in base.

In addition

6. New costs at most 10% more total tokens per success than rg, on all tasks and on the held-out tasks alone.
7. The semantic pair checks, Rust tests and existing benchmarks pass, and navigation on pinned Angular and VS Code shows no material regression in latency, memory or index size.
8. CI is green and review findings are closed.

The gate needs every task of both sets with the same three or more trials for both providers in rg, base and new. A missing cell counts as a failure. A baseline without passes or with zero cost shows no saving. Journals combine only if driver, models, seed, tasks, projects and binaries agree, and the gate accepts only the settings and the base binary on this page. After a failed confirmation the held-out set becomes development data. A new confirmation then needs new held-out tasks that are fixed before the next build is measured.

## Amendments

All of these were made after the development baseline and before any confirmation run. They make the protocol stricter or fix an instrument. Prompts, the arms and the thresholds did not change. The confirmation runs every arm again with the amended driver.

- One label of the semantic pair “flag passed to a callee” was wrong, as execution showed. It was corrected to one certain send. A pair about values that change on the way was added.
- d08 accepted a fix that never caches. Its checks now observe that a repeated quote is not priced again, and the validation proves that the uncached variant fails.
- Submitted, expected and unsafe values now share one normalisation. A dangerous answer in another spelling had counted as merely wrong.
- The comparison with rg now also has to hold on the held-out tasks alone.
- The gate requires the complete set of cells, compatible journals and a usable baseline.
- Source lines are counted after the output limit.
- Edited code needs a sandbox, its result cannot be forged by printing one, and working copies come from the pinned tree.
- Project code can no longer change what the checks compare or report, and reads nothing outside of its folder.
- d07 accepted a key without the name of the operation. A check now looks for keys that a charge and a refund of different orders share.
- The gate checks the SHA-256 of the base binary. A limit that is met exactly passes, which floating point had prevented.
- A check cannot pass because project code replaced a part of promises, a whole number counts the same with and without a fraction, a tool that crashes makes the attempt run again, and a run is complete only with every trial it was started with.
- Three held-out checks were tightened without showing a candidate to them. h08 no longer renames an unexpected outcome, h09 holds the first mutation open to see that the second one waits, and h15 records requested waits instead of measuring time.
- The functions that record and finish checks are imported by the check. They used to be globals, so an edited module could report passed checks before the real ones ran.
- d07 now checks address, method and body of both requests. An edit with a perfect key could have charged through the wrong endpoint.
- The gate compares projects and driver with the current files as well, and a daemon that ends without a reply counts as a broken tool, not as a mistake of the model.
- An unbounded label of a semantic pair needs a program that repeats the effect. Returned callbacks are called for it.
- A pair counts as silent when an incomplete or missing summary says nothing about an effect. It used to be read as a claim of none.
- d09 now looks for a stored row of the losing call. An edit that stores first and checks later had passed. h12 checks keys that differ only in type, as its prompt demands, again without showing a candidate. Both have a mutant that proves the check.
- d05 now checks the events, the audit rows and the types of every exported function around the change. An edit that dropped one of these effects or changed another signature had passed. d07 reads the key the way the platform does, so it no longer depends on the case of the name or the kind of the headers object.
- An arm that forces an option now rejects every other option. These arms had accepted a limit that changes the size of the output, so their results were not comparable. They are not part of the gate.
- d08 checks that the cache stays private, h11 and h14 that the promise rejects with the very same error, and h15 that callers with three arguments still compile. The prompts had always asked for it. The held-out checks were changed without showing a candidate, and each has a mutant.
- Results are split at line feeds only, and one that cannot be read counts as a crash of the edited code.
- d07 now repeats a charge whose first request ended in a timeout. An edit that remembers its key only after a success had passed, although it charges twice. A mutant proves the check.
- Output of edited code that is no text no longer counts as a broken tool. A source line behind a cut that falls between two lines is not counted.
- A semantic pair about the input of a write needs a write, in the execution and in the card. Without one it counts as silent.
- An attempt only counts if every request was answered by the configured model. The driver runs it again otherwise, and the report rejects a journal that holds one. All earlier journals meet this.
- d07 now charges two fractional amounts of one order. A key made of the rounded amount had passed. A mutant proves the check.
- h01 now measures its interval from the end of a run that takes longer than the interval, for a success and for a failure, again without showing a candidate. An edit that starts the interval with the run had passed. A mutant proves the check.
- A response without the name of a model counts as one of another model, and an arm that forces an option needs a value for it.
- d07 now looks at both requests around the timeout. An edit that skips the second one and invents a result had passed. h12 checks NaN and signed zeros, which its strict comparison decides, again without showing a candidate. Both have a mutant that proves the check.

## Confirmation

One confirmation ran on 2026-12-23 with a build of 50cfc54 as new. All 840 attempts are complete, 28 tasks with three trials in five arms for both providers. The gate said **NO-GO**, because total tokens fell by less than 20%.

| Change of new | against base | 95% interval | against rg | 95% interval |
| --- | --- | --- | --- | --- |
| total tokens per success | -15.1% | -22.4% to -7.4% | -6.6% | -17.2% to +7.6% |
| without cache reads | -0.6% | -7.7% to +7.7% | +0.1% | -8.8% to +12.0% |
| source lines per success | -6.7% | -15.6% to +3.6% | -31.4% | -39.5% to -20.4% |
| turns | -18.1% | -23.0% to -13.1% | -9.1% | -15.1% to -2.4% |

| Provider | total tokens against base | passes new, base, rg | unsafe new, base, rg |
| --- | --- | --- | --- |
| Claude | -9.6% | 83, 82, 83 of 84 | 0, 2, 0 |
| Codex | -20.6% | 84, 84, 84 of 84 | 0, 0, 0 |

The saving is almost entirely cache reads. Without them it cannot be told from zero, and neither can the saving against rg. Every other line of the gate that the report checks held. The accuracy of all arms is close to the maximum, so these tasks cannot show a gain in it.

The engine has changed since then, and no build after 50cfc54 has a confirmation. The held-out tasks are development data now. These checks were tightened after the run, so the numbers above belong to the earlier ones.

- h05 compiles callers with two arguments, an empty object and an own function. A required object had passed.
- h10 expects the very same first error, also if it is a text. A new error with the same message had passed.
- d07 checks the host of both requests and that each of them has a key. An edit that sends payments to another host, or refunds without a key, had passed.
- h02 compiles callers with a number and with both kinds of functions. The option could stay a number for the compiler.
- h15 expects the very same last error, and d05 the exact parameters of the other exported functions.

### Navigation

The build of 19d42d2 ran against base on the pinned Angular and VS Code, in both orders, with 40 calls for each number. Both builds found the same callers.

| | Angular base | Angular new | VS Code base | VS Code new |
| --- | --- | --- | --- | --- |
| cold index | 23.7 / 23.2 s | 23.3 / 23.9 s | 144.0 / 144.3 s | 143.9 / 147.3 s |
| callers p50 | 39.6 / 40.4 ms | 39.4 / 41.2 ms | 65.0 / 64.8 ms | 64.0 / 64.7 ms |
| callers p95 | 47.7 / 48.7 ms | 45.8 / 48.9 ms | 72.2 / 77.3 ms | 73.6 / 75.0 ms |
| impact p50 | 40.7 / 41.6 ms | 41.3 / 41.7 ms | 84.1 / 88.7 ms | 86.6 / 86.0 ms |
| inspect p50 | 49.7 / 54.1 ms | 59.1 / 67.1 ms | 67.4 / 65.7 ms | 128.9 / 124.3 ms |
| inspect p95 | 63.9 / 68.9 ms | 73.2 / 81.6 ms | 80.0 / 74.3 ms | 251.7 / 991.6 ms |
| peak memory | 725 / 725 MiB | 722 / 725 MiB | 5,131 / 3,373 MiB | 5,642 / 4,335 MiB |
| index on disk | 318 / 318 MiB | 317 / 317 MiB | 1,961 / 1,961 MiB | 1,962 / 1,962 MiB |

Later commits only change the analysis behind inspect. Inspect is slower because it follows more code. Peak memory on VS Code differs so much between runs of one build that these two runs cannot rule out an increase.

## Semantic pairs

[pairs.toml](../benchmarks/decisions/pairs.toml) holds small programs that differ in one decisive fact, such as a repeated send, a default clock or a failure after a write. [decision_pairs.py](../scripts/decision_pairs.py) runs each program in Node 24 to confirm its label, then compares the claims of the card. A missing warning counts as silent and a contradicting claim as wrong. CI requires zero of both.

## Run

```sh
python3 scripts/decision_benchmark.py --live --journal run.jsonl --sets dev heldout \
  --arms rg base new --trials 3 --base "$BASE" --new target/release/astlynx \
  --corpora "$CORPORA" --tools "$TOOLS"
python3 scripts/decision_report.py run.jsonl --gate --tasks
```

Live runs consume subscription usage and send the listed public or synthetic code to the selected providers. No API key is used.
