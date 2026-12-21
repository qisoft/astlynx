import json
import unittest
from contextlib import nullcontext
from tempfile import TemporaryDirectory
from pathlib import Path
from unittest.mock import patch
from types import SimpleNamespace
import comprehension as study


class ComprehensionTests(unittest.TestCase):
    def test_scoring_requires_exact_evidence(self):
        for case in study.CASES:
            decision, sites = case[2:4]
            self.assertTrue(study.correct(case, [decision, *reversed(sites)]))
            for bad in ([], ["unknown"], [decision], [decision, *sites, sites[0]]):
                self.assertFalse(study.correct(case, bad))
            for site in sites:
                name, line = site.split(":")
                self.assertTrue(study.SOURCES[name].splitlines()[int(line) - 1].strip())

    def test_no_writes_or_unlisted_files(self):
        reader = study.Reader(Path("/tmp"), "unused", "projection", "expired")
        with self.assertRaises(ValueError):
            reader.invoke("read", "../hidden")
        with self.assertRaises(ValueError):
            reader.invoke("edit", "entry.ts", 1, "x", "y")
        with self.assertRaises(ValueError):
            reader.invoke("inspect", "expired", "--changed")

    def test_simulated_cli_reports_session_usage_and_file_reads(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "entry.ts").write_text(study.SOURCES["entry.ts"])
            reader = study.Reader(root, "unused", "projection", "expired")
            case = study.CASES[2]
            replies = iter([["read", "entry.ts"], ["done", ["no", "entry.ts:8"]]])

            def decide(prompt, record, rates):
                record.update(total_tokens=32, input_tokens=24, output_tokens=8, cache_read_tokens=4)
                return json.dumps(next(replies))

            args = SimpleNamespace(transport="cli", model="test", live=True,
                                   provider="codex", turns=4, rates=None)
            with patch.object(study.bench, "session", return_value=nullcontext(decide)):
                row = study.bench.evaluate(
                    reader, args, 1, "cold", case_id=2,
                    task_prompt=study.task_prompt("projection", case),
                    verifier=lambda root, name, task, answer: study.correct(case, answer),
                )
            self.assertEqual(row["status"], "pass")
            self.assertEqual(row["reads"], 1)
            self.assertEqual(row["model_calls"], 2)
            self.assertEqual(row["total_tokens"], 64)
            self.assertEqual(study.bench.summarize([row])["successes"], 1)
