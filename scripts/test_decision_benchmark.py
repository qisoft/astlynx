import json
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace

import decision_benchmark as bench
import decision_report as report
import decision_tasks as tasks


def options(**extra):
    return SimpleNamespace(
        binaries={}, models={"codex": "m", "claude": "m"}, effort="low", tools="/nonexistent", corpora="/nonexistent",
        **extra)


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

    def test_grading_separates_unsafe_wrong_and_abstained(self):
        task = {"expected": {"a": "yes", "n": 2}, "unsafe": {"n": [1]}}
        grade = lambda answer: tasks.grade_decision(task, answer)[0]
        self.assertEqual(grade({"a": "Yes", "n": "2"}), "pass")
        self.assertEqual(grade({"a": "unknown", "n": 2}), "abstain")
        self.assertEqual(grade({"a": "no", "n": 2}), "wrong")
        self.assertEqual(grade({"a": "unknown", "n": 1}), "unsafe")
        self.assertEqual(grade({"a": "yes"}), "wrong")
        self.assertEqual(grade([]), "wrong")
        check = lambda ok, safety: {"name": "x", "ok": ok, "safety": safety}
        self.assertEqual(tasks.grade_edit({"checks": [check(True, True)]})[0], "pass")
        self.assertEqual(tasks.grade_edit({"checks": [check(False, True)]})[0], "unsafe")
        self.assertEqual(tasks.grade_edit({"build": "x"})[0], "wrong")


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

    def session(self, replies):
        @contextmanager
        def opened(*_, **__):
            def decide(text, record, rates):
                self.seen.append(text)
                record.update(input_tokens=10, output_tokens=2, total_tokens=12, cache_read_tokens=4,
                              cache_write_tokens=0, reasoning_tokens=0)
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

    def test_decision_attempts_cannot_write(self):
        task = next(t for t in tasks.load(["dev"]) if t["id"] == "d02-cache-price")
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            project = bench.Project(tmp, "orders", None, options())
            replies = iter([["replace", "src/pricing.ts", "0.2", "0.3"], ["done", task["expected"]]])
            row = bench.attempt(project, options(), task, "rg", "claude", 1, self.session(replies))
        self.assertEqual((row["status"], row["edits"]), ("pass", 0))
        self.assertIn("read-only", self.seen[1])


class Report(unittest.TestCase):
    def rows(self, new_tokens, new_status="pass", tasks_count=24):
        out = []
        for provider in ("codex", "claude"):
            for i in range(tasks_count):
                for trial in range(3):
                    for arm in ("base", "new", "rg"):
                        tokens = new_tokens if arm == "new" else 1000
                        out.append(dict(
                            provider=provider, arm=arm, task=f"t{i}", trial=trial, set="heldout" if i % 2 else "dev",
                            status=new_status if arm == "new" and i == 0 else "pass", total_tokens=tokens + i,
                            cache_read_tokens=100, source_lines=tokens // 10, turns=3, tool_calls=2, elapsed_ms=5))
        return out

    def decide(self, rows):
        checks, _, _ = report.gate(report.group(rows), rows)
        return checks

    def test_gate(self):
        self.assertTrue(all(self.decide(self.rows(700)).values()))
        self.assertFalse(all(self.decide(self.rows(850)).values()))
        self.assertFalse(all(self.decide(self.rows(700, tasks_count=12)).values()))
        unsafe = self.decide(self.rows(700, "unsafe"))
        self.assertFalse(unsafe["all tasks: codex unsafe answers do not increase"])
        self.assertFalse(unsafe["all tasks: codex accuracy is not lower"])
        partial = [r for r in self.rows(700) if (r["arm"], r["task"], r["trial"]) != ("new", "t3", 2)]
        self.assertFalse(all(self.decide(partial).values()))
        without_rg = [r for r in self.rows(700) if r["arm"] != "rg"]
        self.assertFalse(all(self.decide(without_rg).values()))

    def test_failures_stay_in_the_numerator(self):
        rows = [dict(status="pass", total_tokens=10, cache_read_tokens=0), dict(status="wrong", total_tokens=30, cache_read_tokens=0)]
        self.assertEqual(report.per_success(rows, "total"), 40)


if __name__ == "__main__":
    unittest.main()
