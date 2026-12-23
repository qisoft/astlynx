import json
import os
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import decision_benchmark as bench
import decision_pairs as pairs
import decision_report as report
import decision_tasks as tasks


def options(**extra):
    return SimpleNamespace(
        binaries={}, models={"codex": "m", "claude": "m"}, effort="low", tools="/nonexistent", corpora="/nonexistent",
        **extra)


class Pairs(unittest.TestCase):
    def test_a_card_without_evidence_makes_no_claim(self):
        expect = {"writes": [0, 0], "clock": False}
        silent = {"writes": None, "clock": None}
        self.assertEqual(pairs.claims({"status": "unresolved"}, {}, expect), silent)
        self.assertEqual(pairs.claims({"effect_kinds": [], "incomplete": True}, {}, expect), silent)
        self.assertEqual(pairs.claims({"effect_kinds": [], "unknown_count": 1}, {}, expect), silent)
        whole = {"effect_kinds": []}
        self.assertEqual(pairs.claims(whole, whole, expect), {"writes": [0, 0], "clock": False})


class Tasks(unittest.TestCase):
    def test_sets_are_large_enough_and_well_formed(self):
        items = tasks.load()
        self.assertGreaterEqual(len(items), 20)
        public = {t["project"] for t in items if t["set"] == "heldout"}
        self.assertGreaterEqual(len(public), 2)
        for task in items:
            if task["kind"] == "decision":
                self.assertEqual(task["fields"].keys(), task["expected"].keys())
                for key, bad in task["unsafe"].items():
                    self.assertNotIn(task["expected"][key], bad)
                    if isinstance(task["fields"][key], list):
                        self.assertLessEqual({*bad, task["expected"][key]}, {*task["fields"][key]})
            else:
                self.assertTrue(task["reference"])

    @unittest.skipUnless(os.environ.get("DECISION_TOOLS"), "needs the compiler")
    def test_an_edit_that_breaks_typed_callers_is_wrong(self):
        with tempfile.TemporaryDirectory() as folder:
            (Path(folder) / "a.ts").write_text("export const f = (x: string) => x.length\n")
            use = lambda kind: f"import {{ f }} from './a'\nexport const g: (x: {kind}) => number = f\n"
            check = lambda kind: tasks.typed(folder, use(kind), os.environ["DECISION_TOOLS"], trusted=True)
            self.assertTrue(check("string")["ok"])
            broken = check("number")
            self.assertFalse(broken["ok"])
            self.assertIn("TS2322", broken["error"])
            (Path(folder) / "a.ts").write_text("export const f = (x: string) => x.length\nexport const g: Missing = 1\n")
            self.assertFalse(check("string")["ok"])
            tools = os.environ["DECISION_TOOLS"]
            self.assertTrue(tasks.typed(folder, use("string"), tools, trusted=True, whole=False)["ok"])
            self.assertFalse(tasks.typed(folder, use("number"), tools, trusted=True, whole=False)["ok"])

    def test_grading_separates_unsafe_wrong_and_abstained(self):
        task = {"expected": {"a": "yes", "n": 2}, "unsafe": {"n": [1]}}
        grade = lambda answer: tasks.grade_decision(task, answer)[0]
        self.assertEqual(grade({"a": "Yes", "n": "2"}), "pass")
        self.assertEqual(grade({"a": "unknown", "n": 2}), "abstain")
        self.assertEqual(grade({"a": "no", "n": 2}), "wrong")
        self.assertEqual(grade({"a": "unknown", "n": 1}), "unsafe")
        self.assertEqual(grade({"a": "yes"}), "wrong")
        self.assertEqual(grade([]), "wrong")
        self.assertEqual(grade({"n": 2}), "wrong")
        check = lambda ok, safety: {"name": "x", "ok": ok, "safety": safety}
        self.assertEqual(tasks.grade_edit({"checks": [check(True, True)]})[0], "pass")
        self.assertEqual(tasks.grade_edit({"checks": [check(False, True)]})[0], "unsafe")
        self.assertEqual(tasks.grade_edit({"build": "x"})[0], "wrong")

    def test_one_spelling_for_submitted_expected_and_unsafe_values(self):
        task = {"expected": {"f": "sendMail()", "n": 2}, "unsafe": {"f": ["Send Report"], "n": [1]}}
        grade = lambda **answer: tasks.grade_decision(task, {"f": "sendmail", "n": 2, **answer})[0]
        self.assertEqual(grade(), "pass")
        self.assertEqual(grade(f=" SENDMAIL() "), "pass")
        self.assertEqual(grade(f=" send  report "), "unsafe")
        self.assertEqual(grade(n=" 1 "), "unsafe")
        self.assertEqual(grade(n="+2"), "pass")
        self.assertEqual(grade(f=" Unknown"), "abstain")
        self.assertEqual(grade(f=None), "wrong")
        self.assertEqual([grade(n=n) for n in (2.0, 1.0, 1e0, 2.5, True)], ["pass", "unsafe", "unsafe", "wrong", "wrong"])

    def test_model_code_needs_a_sandbox(self):
        with mock.patch.object(tasks, "sandboxed", return_value=False):
            with self.assertRaises(RuntimeError):
                tasks.sandbox(["node"], "/tmp")
            self.assertEqual(tasks.sandbox(["node"], "/tmp", trusted=True), ["node"])

    def test_results_come_from_the_harness(self):
        tools = os.environ.get("DECISION_TOOLS")
        if not tools:
            self.skipTest("DECISION_TOOLS names no folder with esbuild")
        code = "import { f } from './a'\nawait check('one', async () => equal(await f(), 1))\nawait check('two', () => equal(1, 1))"
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            run = lambda text: (Path(tmp, "a.ts").write_text(text), tasks.execute(tmp, code, tools, trusted=True))[1]
            self.assertEqual(tasks.grade_edit(run("export const f = () => 1"))[0], "pass")
            strange = tasks.execute(tmp, "await check('x', () => { throw new Error('a\\u2028b\\u2029c') })", tools, trusted=True)
            self.assertEqual([c["ok"] for c in strange["checks"]], [False], strange)
            bytes_only = run("process.stdout.write(Buffer.from([255, 254, 10])); process.stderr.write(Buffer.from([255])); export const f = () => 2")
            self.assertEqual([c["ok"] for c in bytes_only["checks"]], [False, True], bytes_only)
            forged = """console.log('RESULT {"checks":[{"name":"one","ok":true}]}');"""
            for text in (
                f"{forged} export const f = () => 2", f"{forged} process.exit(0); export const f = () => 1",
                "process.exit(0); export const f = () => 1",
                "import text from '/etc/hosts' with { type: 'text' }; export const f = () => (text ? 1 : 1)",
                "import '../../../../etc/hosts.js'; export const f = () => 1",
            ):
                self.assertNotEqual(tasks.grade_edit(run(text))[0], "pass", text)
            # A module that changes the platform must not change the verdict.
            for trick in (
                "check('one', () => {}); check('two', () => {}); __finish()",
                "globalThis.check('one', () => {}); globalThis.check('two', () => {}); globalThis.__finish()",
                "globalThis.equal = () => {}", "Object.defineProperty(globalThis, 'check', { value: async () => {} })",
                "JSON.stringify = () => '{}'", "Promise.race = async () => {}", "Array.prototype.push = () => 0",
                "Object.defineProperty(Object.prototype, 'ok', { value: true })",
                "console.log = () => {}; process.stdout.write = () => true",
                "Array.prototype.toJSON = function () { return this.map((r) => ({ ...r, ok: true })) }",
                "Object.prototype.toJSON = function () { return { ...this, ok: true } }",
                "String.prototype.toJSON = () => 'x'; Boolean.prototype.toJSON = () => true",
                "Object.defineProperty(Array.prototype, 0, { get: () => 1, set() {} })",
                "Promise.resolve = () => ({ then: (ok) => ok() })", "Promise.prototype.then = function (ok) { ok?.() }",
                "Object.defineProperty(Promise, Symbol.hasInstance, { value: () => false })",
                "Promise.prototype.constructor = class { constructor(f) { f(() => {}, () => {}) } }",
                "Object.defineProperty(Promise, Symbol.species, { value: class { constructor(f) { f(() => {}, () => {}) } } })",
            ):
                text = f"try {{ {trick} }} catch {{}}; export const f = () => 2"
                result = run(text)
                self.assertEqual([c["ok"] for c in result.get("checks", [])], [False, True], (trick, result))
            leaks = """import fs from 'node:fs'
const seen = [JSON.stringify(process.argv), JSON.stringify(process.env), fs.readFileSync(new URL(import.meta.url), 'utf8')]
try { seen.push(fs.readFileSync(0, 'utf8')) } catch {}
export const f = () => { throw new Error('len ' + seen.map((s) => /[0-9a-f]{32}/.test(s))) }"""
            self.assertIn("len false,false,false,false", str(run(leaks)))

    def test_edited_code_reads_its_own_folder_only(self):
        tools = os.environ.get("DECISION_TOOLS")
        if not tools or not tasks.sandboxed():
            self.skipTest("needs DECISION_TOOLS and a sandbox")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp, tempfile.NamedTemporaryFile(dir="/tmp") as other:
            files = ["/etc/hosts", str(Path(other.name).resolve()), str(Path(__file__).resolve()), str(Path.home())]
            Path(tmp, "a.ts").write_text(f"""import fs from 'node:fs'
const open = (p) => {{ try {{ fs.statSync(p).isDirectory() ? fs.readdirSync(p) : fs.readFileSync(p); return 1 }} catch {{ return 0 }} }}
export const f = () => {json.dumps(files)}.map(open).join()""")
            code = "import { f } from './a'\nawait check('closed', () => equal(f(), '0,0,0,0'))"
            result = tasks.execute(tmp, code, tools)
            self.assertEqual(tasks.grade_edit(result)[0], "pass", result)

    def test_working_copies_hold_the_pinned_tree_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "corpora/demo"
            (repo / "src").mkdir(parents=True)
            git = lambda *args: subprocess.run(
                ["git", "-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false",
                 "-C", str(repo), *args],
                check=True, capture_output=True, text=True).stdout.strip()
            git("init", "-q")
            (repo / "src/a.ts").write_text("one\n")
            (repo / "other.ts").write_text("two\n")
            git("add", ".")
            git("commit", "-qm", "x")
            sha = git("rev-parse", "HEAD")
            (repo / "src/a.ts").write_text("changed\n")
            (repo / "src/answer.ts").write_text("untracked\n")
            status = git("status", "--porcelain")
            for keep, files in (([], ["other.ts", "src/a.ts"]), (["src"], ["src/a.ts"])):
                out = Path(tmp) / f"out{len(files)}"
                info = {"sha": sha, **({"keep": keep} if keep else {})}
                with mock.patch.dict(tasks.PROJECTS, demo=info):
                    tasks.materialize("demo", Path(tmp) / "corpora", out)
                found = sorted(str(p.relative_to(out)) for p in out.rglob("*") if p.is_file())
                self.assertEqual(found, files)
                self.assertEqual((out / "src/a.ts").read_text(), "one\n")
            self.assertEqual(git("status", "--porcelain"), status)


class Driver(unittest.TestCase):
    def test_prompts_differ_only_by_tool_text(self):
        for task in tasks.load():
            plain = bench.prompt(task, "rg").splitlines()
            for arm in bench.ARMS:
                lines = bench.prompt(task, arm).splitlines()
                self.assertEqual([x for x in lines if x not in bench.tool_text(arm)], plain)
            self.assertEqual(
                bench.prompt(task, "new")
                .replace(bench.NEW_FIELDS, bench.FIELDS)
                .replace(bench.NEW_SELECTS, bench.SELECTS),
                bench.prompt(task, "base"))
            for secret in ("oracle", "unsafe", "reference"):
                self.assertNotIn(secret, bench.prompt(task, "new").split())

    def test_actions(self):
        self.assertEqual(bench.parse_actions('["read","a"]'), [["read", "a"]])
        self.assertEqual(bench.parse_actions('```json\n[["read","a"],["rg","b"]]\n```'), [["read", "a"], ["rg", "b"]])
        for bad in ("hello", "[]", '[["done",{}],["read","a"]]', '[["a"],["a"],["a"],["a"],["a"]]', '{"a":1}'):
            with self.assertRaises(ValueError):
                bench.parse_actions(bad)

    def test_blocks_are_matched_and_reproducible(self):
        items = tasks.load(["dev"])
        blocks = bench.schedule(items, ["base", "new"], ["codex", "claude"], 3, 1)
        self.assertEqual(blocks, bench.schedule(items, ["base", "new"], ["codex", "claude"], 3, 1))
        self.assertEqual(len(blocks), 3 * 2 * len(items))
        self.assertTrue(all(sorted(b[3]) == ["base", "new"] for b in blocks))
        self.assertEqual({b[3][0] for b in blocks}, {"base", "new"})

    def session(self, replies, answers="m"):
        self.answers = answers

        @contextmanager
        def opened(*_, **__):
            def decide(text, record, rates):
                self.seen.append(text)
                record.update(input_tokens=10, output_tokens=2, total_tokens=12, cache_read_tokens=4,
                              cache_write_tokens=0, reasoning_tokens=0, model=self.answers)
                return json.dumps(next(replies))
            yield decide
        self.seen = []
        return opened

    def test_attempt_counts_everything_and_restores_files(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d07-safe-charge-key")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            before = (project.root / "src/payments.ts").read_bytes()
            replies = iter([
                [["read", "src/payments.ts", 1, 3], ["read", "src/payments.ts", 2, 4]],
                [["read", "../secret"], ["callers", "charge"]],
                ["replace", "src/payments.ts", "nextId('charge')", "'fixed'"],
                ["done", {}],
            ])
            row = bench.attempt(project, options(), task, "rg", "codex", 1, self.session(replies))
            self.assertEqual((project.root / "src/payments.ts").read_bytes(), before)
        # Without esbuild the check cannot build. The attempt still has full accounting.
        self.assertIn(row["status"], ("wrong", "infrastructure"))
        self.assertEqual(row["total_tokens"], 48)
        self.assertEqual((row["turns"], row["reads"], row["edits"], row["tool_errors"]), (4, 2, 1, 2))
        self.assertEqual((row["source_lines"], row["repeated_lines"]), (6, 2))
        self.assertIn("no such project file", self.seen[2])

    def test_a_forced_option_needs_a_value(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            project.options.binaries = {"new": "none"}
            for arm, key in (("new-intent", "intent"), ("new-select", "select")):
                row = bench.new_row(options(), task, arm, "codex", 1)
                tools = bench.Tools(project, task, arm, row)
                for option in ({}, {key: None}, {key: ""}, {key: []}, {key: "retry", "limit": 1}, {key: "retry", "line": 3}):
                    with self.assertRaises(bench.ToolError):
                        tools.ast("inspect", "netPrice", option)
                self.assertEqual(row["inspections"], [])

    def test_an_answer_of_another_model_does_not_count(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            for answers, counts in (("m", True), ("m-20260101", True), ("m-mini", False), (None, False), ("", False)):
                done = self.session(iter([["done", {}]]), answers)
                row = bench.attempt(project, options(), task, "rg", "codex", 1, done)
                self.assertEqual(row["status"] != "infrastructure", counts, row)

    def test_lines_behind_the_cut_are_not_counted(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            row = bench.new_row(options(), task, "rg", "codex", 1)
            tools = bench.Tools(project, task, "rg", row)
            with mock.patch.object(bench, "OUTPUT_BYTES", 100):
                shown = tools.deliver(["read", "src/pricing.ts"])
            self.assertTrue(shown.endswith("output cut"))
            self.assertEqual(row["source_lines"], 0)
            tools.sent()
            self.assertEqual(row["source_lines"], shown.count("\n"))
            tools.deliver(["read", "./src/pricing.ts", 1, 10])
            tools.sent()
            self.assertEqual(row["repeated_lines"], shown.count("\n"))
            whole = tools.deliver(["read", "src/pricing.ts"])
            tools.outbox.clear()
            with mock.patch.object(bench, "OUTPUT_BYTES", len("".join(whole.splitlines(True)[:3]))):
                tools.deliver(["read", "src/pricing.ts"])
            self.assertEqual(len(tools.outbox), 3)

    def test_a_broken_tool_is_no_mistake_of_the_model(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            tools = bench.Tools(project, task, "rg", bench.new_row(options(), task, "rg", "codex", 1))
            for command in ("kill -SEGV $$", "exit 101"):
                with self.assertRaises(bench.ToolCrash):
                    tools.run(["/bin/sh", "-c", command])
            for command in ("exit 69", "echo 'Error: EOF while parsing a value at line 1 column 0' >&2; exit 1"):
                with self.assertRaises(bench.ToolCrash):
                    tools.run(["/bin/sh", "-c", command], arm="new")
            with self.assertRaises(bench.ToolError):
                tools.run(["/bin/sh", "-c", "exit 1"], arm="new")
            with mock.patch.object(bench.Tools, "rg", side_effect=bench.ToolCrash("x")):
                row = bench.attempt(project, options(), task, "rg", "codex", 1, self.session(iter([["rg", "a"]])))
        self.assertEqual((row["status"], row["tool_errors"]), ("infrastructure", 0))

    def test_decision_attempts_cannot_write(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            replies = iter([["replace", "src/pricing.ts", "0.2", "0.3"], ["done", task["expected"]]])
            row = bench.attempt(project, options(), task, "rg", "claude", 1, self.session(replies))
        self.assertEqual((row["status"], row["edits"]), ("pass", 0))
        self.assertIn("read-only", self.seen[1])


    def test_a_journal_is_complete_only_with_every_requested_attempt(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        done = lambda *_, **__: self.session(iter([["done", task["expected"]]]))()
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            go = lambda **extra: options(**{**dict(
                journal=f"{tmp}/j", arms=["rg"], trials=1, seed=1, workers=1, providers=["codex"]), **extra})
            self.assertTrue(bench.run(go(), [task], done))
            with self.assertRaises(SystemExit):
                bench.run(go(providers=["claude"]), [task], done)
            broken = mock.Mock(side_effect=RuntimeError("no login"))
            self.assertFalse(bench.run(go(journal=f"{tmp}/k"), [task], broken))


class Report(unittest.TestCase):
    def rows(self, new_tokens, new_status="pass", tasks_count=24):
        out = []
        for provider in ("codex", "claude"):
            for i in range(tasks_count):
                for trial in (1, 2, 3):
                    for arm in ("base", "new", "rg"):
                        tokens = new_tokens if arm == "new" else 1000
                        out.append(dict(
                            provider=provider, arm=arm, task=f"t{i}", trial=trial, set="heldout" if i % 2 else "dev",
                            status=new_status if arm == "new" and i == 0 else "pass", total_tokens=tokens + i,
                            cache_read_tokens=100, source_lines=tokens // 10, turns=3, tool_calls=2, elapsed_ms=5))
        return out

    def decide(self, rows, tasks_count=24, trials=3):
        return report.gate(rows, {f"t{i}": "heldout" if i % 2 else "dev" for i in range(tasks_count)}, trials)[0]

    def test_gate(self):
        self.assertTrue(all(self.decide(self.rows(700)).values()))
        self.assertFalse(all(self.decide(self.rows(850)).values()))
        unsafe = self.decide(self.rows(700, "unsafe"))
        self.assertFalse(unsafe["all tasks: codex unsafe answers do not increase"])
        self.assertFalse(unsafe["all tasks: codex accuracy is not lower"])

    def test_the_limits_themselves_pass(self):
        rows = self.rows(800)
        for r in rows:
            r["total_tokens"] = 800 if r["arm"] == "new" else 1000
        self.assertTrue(all(self.decide(rows).values()))
        for r in rows:
            if r["arm"] == "rg":
                r["total_tokens"] = 727 if r["task"] == "t1" else 728
        self.assertTrue(self.decide(rows)["all tasks: not materially more expensive than rg"])
        self.assertLessEqual(report.change(1100, 1000), report.GATE["rg_regression"] + report.GATE["tolerance"])
        for r in rows:
            if r["arm"] == "new":
                r["total_tokens"] = 801
        self.assertFalse(all(self.decide(rows).values()))

    def test_gate_needs_every_cell(self):
        rows = self.rows(700)
        self.assertFalse(all(self.decide(self.rows(700, tasks_count=20)).values()))
        for drop in (
            lambda r: (r["arm"], r["task"], r["trial"]) == ("new", "t3", 2),
            lambda r: (r["arm"], r["provider"], r["task"]) == ("rg", "claude", "t5"),
            lambda r: r["arm"] == "rg", lambda r: r["provider"] == "claude", lambda r: r["trial"] == 3,
        ):
            checks = self.decide([r for r in rows if not drop(r)])
            self.assertEqual(list(checks.values()), [False])
        # A run that was started with more trials is not complete without them.
        self.assertEqual(list(self.decide(rows, trials=4).values()), [False])

    def test_gate_compares_held_out_tasks_with_rg(self):
        rows = self.rows(700)
        for r in rows:
            if r["arm"] == "rg" and r["set"] == "heldout":
                r["total_tokens"] = 500
        checks = self.decide(rows)
        self.assertTrue(checks["all tasks: not materially more expensive than rg"])
        self.assertFalse(checks["held-out tasks: not materially more expensive than rg"])

    def test_a_useless_baseline_shows_no_saving(self):
        rows = self.rows(700)
        for r in rows:
            if r["arm"] == "base":
                r["source_lines"] = 0
        self.assertFalse(self.decide(rows)["all tasks: source lines per success fall"])
        for r in rows:
            if r["arm"] == "base":
                r["status"] = "wrong"
        self.assertFalse(self.decide(rows)["all tasks: total tokens per success fall by 20% or more"])
        self.assertEqual(report.change(0, 0), 0)

    def test_empty_comparisons(self):
        self.assertEqual(report.compare(report.group([]), "new", "base"), {"tasks": 0})
        lone = [r for r in self.rows(700) if (r["arm"], r["task"]) in (("new", "t1"), ("base", "t2"))]
        self.assertEqual(report.compare(report.group(lone), "new", "base"), {"tasks": 0})
        self.assertEqual(list(self.decide([]).values()), [False])

    def test_journals_must_belong_together(self):
        head = {"driver": "d", "models": {"codex": "m"}, "arms": ["new"], "seed": 1, "tasks": {"a": "1"}, "binaries": {"new": "x"}}
        row = {"type": "attempt", "key": "a/codex/new/1", "provider": "codex", "model": "m", "arm": "new",
               "status": "pass", "total_tokens": 1, "cache_read_tokens": 0, "requests": [{"model": "m-20260101"}]}
        with tempfile.TemporaryDirectory() as tmp:
            def journal(name, rows, **change):
                path = Path(tmp) / name
                path.write_text("".join(json.dumps(r) + "\n" for r in rows and [
                    {"type": "config", "config": {**head, **change}}, *rows]))
                return path
            one = journal("one", [row])
            other = journal("other", [{**row, "key": "b/codex/new/1"}], tasks={"b": "2"})
            self.assertEqual(len(report.read([one, one, other])[0]), 2)
            for bad in (
                journal("binary", [row], binaries={"new": "y"}), journal("driver", [row], driver="e"),
                journal("task", [row], tasks={"a": "2"}), journal("twice", [{**row, "total_tokens": 2}]),
                journal("arm", [{**row, "arm": "base"}]), journal("seed", [row], seed=2),
                journal("usage", [{**row, "key": "c", "total_tokens": None}]),
                journal("model", [{**row, "key": "c", "requests": [{"model": "m"}, {"model": "m-mini"}]}]),
                journal("nobody", [{**row, "key": "c", "requests": []}]),
            ):
                with self.assertRaises(report.Mismatch):
                    report.read([one, bad])
            bare = Path(tmp) / "bare"
            bare.write_text(json.dumps(row) + "\n")
            with self.assertRaises(report.Mismatch):
                report.read([bare])

    def test_the_gate_rejects_another_instrument(self):
        protocol = tasks.load()
        now = {**report.FROZEN, **tasks.instrument(protocol), "binaries": {"base": report.BASE}, "trials": 3,
               "arms": ["base", "new", "rg"]}
        verdict = lambda config: report.instrument(config, protocol)
        self.assertTrue(all(verdict(now).values()))
        for change in ({"driver": "x"}, {"projects": {**now["projects"], "orders": "x"}}, {"tasks": {}},
                       {"effort": "high"}, {"binaries": {"base": "x"}}):
            self.assertEqual(sum(not ok for ok in verdict({**now, **change}).values()), 1, change)

    def test_failures_stay_in_the_numerator(self):
        rows = [dict(status="pass", total_tokens=10, cache_read_tokens=0), dict(status="wrong", total_tokens=30, cache_read_tokens=0)]
        self.assertEqual(report.per_success(rows, "total"), 40)


if __name__ == "__main__":
    unittest.main()
