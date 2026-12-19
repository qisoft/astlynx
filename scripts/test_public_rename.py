"""Offline fixtures. All model decisions are scripted, including the CLI integration."""

import io
import json
import os
import tempfile
import unittest
from contextlib import nullcontext, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import public_rename as public

CASE = {
    "repo": "angular",
    "task": "rename",
    "name": "archive",
    "new": "persist",
    "origin": "src/orders.ts",
    "line": 1,
    "scope": ["src/"],
    "sites": ["src/orders.ts:1", "src/caller.ts:1", "src/caller.ts:2"],
    "first": ["hidden answer"],
}
PREVIEW = ["preview", "archive", CASE["origin"]]
TOKEN = "a" * 64
PLAN = {
    "token": TOKEN,
    "summary": {"old_name": "archive", "new_name": "persist"},
    "definition": {"path": CASE["origin"]},
    "result": {"changes": {"orders.ts": [{}]}},
    "review": {"locations": {"src/orders.ts": ["1:17"]}},
}
VERIFIED = {
    "verification": {"matches_plan": True, "failed": []},
    "changed": CASE["sites"],
}


class PublicRename(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.source = base / "public"
        self.state = base / "state"
        self.binary = os.environ.get("TEST_BIN", "absent")
        (self.source / "src").mkdir(parents=True)
        (self.source / "tsconfig.json").write_text(
            '{"include":["src/*.ts"],"typeAcquisition":{"enable":false}}'
        )
        (self.source / CASE["origin"]).write_bytes(b"export function archive() {}\r\n")
        (self.source / "src/caller.ts").write_bytes(
            b"import {archive} from './orders'\r\narchive()\r\n// archive()\r\n"
        )
        (self.source / "theme.ts").write_text("export const archive = 'archive'")
        (self.source / ".gitignore").write_text("hidden.ts\n")
        public.git(self.source, "init", "-q")
        public.git(self.source, "add", ".")
        public.git(
            self.source,
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "snapshot",
        )
        self.commit = public.git(self.source, "rev-parse", "HEAD").strip()

    def worker(self):
        return public.worker(self.source, self.commit, self.binary, self.state)

    def attempt(self, job, mode, actions, **options):
        inputs = []
        steps = iter(actions)

        def decide(text, record, rates):
            inputs.append(text)
            action = next(steps)
            if isinstance(action, Exception):
                raise action
            record.update(input_tokens=2, output_tokens=1, total_tokens=3)
            return json.dumps(action)

        with patch.object(public.bench, "session", return_value=nullcontext(decide)):
            row = public.run_job(
                CASE,
                self.source,
                self.commit,
                mode,
                "codex",
                1,
                self.binary,
                self.state,
                live=True,
                snapshot=job,
                **options,
            )
        self.assertNotIn("hidden answer", "".join(inputs))
        self.assertNotIn("caller.ts", inputs[0])
        self.assertNotIn(TOKEN, "".join(inputs))
        return row, inputs

    def edits(self):
        for site in CASE["sites"]:
            path, line = site.split(":")
            yield ["edit", path, int(line), "archive", "persist"]

    def test_matched_schedule_and_unique_symbols(self):
        cases = [{**CASE, "name": f"symbol{i}"} for i in range(10)]
        self.assertEqual(
            public.manifest(json.dumps(cases + [dict(CASE, task="impact")]), "angular"),
            cases,
        )
        for bad in [cases[:-1], cases + [cases[0]]]:
            with self.assertRaises(ValueError):
                public.manifest(json.dumps(bad), "angular")
        jobs = list(public.schedule(cases, 2, None))
        self.assertEqual(jobs, list(public.schedule(cases, 2, None)))
        self.assertEqual(len({(c["name"], m, p, t) for c, m, p, t in jobs}), 120)
        self.assertTrue(all(job[-1] == 1 for job in jobs[:60]))

    def test_input_guards_and_live_opt_in(self):
        with self.assertRaises(ValueError):
            public.run_job(
                CASE,
                self.source,
                self.commit,
                "rg",
                "codex",
                1,
                self.binary,
                self.state,
            )
        with (
            self.assertRaises(ValueError),
            public.worker(self.source, "0" * 40, self.binary, self.state),
        ):
            self.fail()
        with (
            self.assertRaises(ValueError),
            public.worker(self.source, self.commit, self.binary, self.source),
        ):
            self.fail()
        with self.worker() as job:
            for site in (
                "../src/orders.ts:1",
                "src/orders.ts:1",
                "theme.ts:1",
                "src/orders.ts:0",
                "src/missing.ts:1",
            ):
                with self.assertRaises(ValueError):
                    public.oracle(dict(CASE, sites=CASE["sites"] + [site]), job)
            tools = public.Rename(job, CASE, "agent", "json")
            for action in (
                ["read", "../tsconfig.json", 1],
                ["read", "tsconfig.json", 1],
                ["apply"],
                ["edit", "theme.ts", 1, "archive", "persist"],
                ["edit", CASE["origin"], 1, "archive", "oops"],
                ["rg", "archive"],
            ):
                with self.assertRaises(ValueError):
                    tools.invoke(*action)
        (self.source / "hidden.ts").touch()
        with self.assertRaises(ValueError), self.worker():
            self.fail()

    def test_driver_validates_before_any_model_call(self):
        names = [f"example{i}" for i in range(10)]
        (self.source / CASE["origin"]).write_text(
            "".join(f"export function {name}() {{}}\n" for name in names)
        )
        public.git(
            self.source,
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qam",
            "ten declarations",
        )
        sha = public.git(self.source, "rev-parse", "HEAD").strip()
        manifest = self.source.parent / "cases.json"
        cases = [
            dict(CASE, name=name, line=i, sites=[f"src/orders.ts:{i}"])
            for i, name in enumerate(names, 1)
        ]
        manifest.write_text(json.dumps(cases))
        argv = [
            "public_rename",
            str(manifest),
            "angular",
            str(self.source),
            sha,
            "--state",
            str(self.state),
            "--binary",
            str(Path(__file__)),
        ]
        output = io.StringIO()
        with patch.object(public.bench, "session") as session, redirect_stdout(output):
            with patch("sys.argv", [*argv, "--no-auto-complete"]):
                public.main()
            config = json.loads(output.getvalue())
            self.assertEqual(config["cases"], 10)
            self.assertFalse(config["auto_complete"])
            self.assertEqual(config["protocol"], 4)
            cases[-1]["sites"] = []
            manifest.write_text(json.dumps(cases))
            with patch("sys.argv", [*argv, "--live"]), self.assertRaises(ValueError):
                public.main()
            session.assert_not_called()

    def test_manual_stops_on_first_exact_edit_without_another_request(self):
        with (
            self.worker() as job,
            patch.object(public.Rename, "run", return_value="warm"),
        ):
            for mode in ("agent", "rg"):
                edits = list(self.edits())
                row, inputs = self.attempt(job, mode, [*edits, TimeoutError()])
                self.assertEqual(row["status"], "pass")
                self.assertTrue(row["auto_complete"] and row["files_exact"])
                self.assertEqual(row["manual_completion"], "auto")
                self.assertFalse(row["model_completed"])
                self.assertFalse(row["strict"])
                self.assertNotIn("answer", row)
                self.assertEqual(inputs[1:], ["edited", "edited"])
                self.assertEqual(row["calls"], edits)
                self.assertEqual(row["model_calls"], 3)
                self.assertEqual(row["total_tokens"], 9)
                self.assertEqual(row["tool_output_bytes"], 18)
                summary = public.bench.summarize([row])
                self.assertEqual(summary["auto_completions"], 1)
                self.assertEqual(summary["explicit_completions"], 0)
                self.assertEqual(summary["strict_pass_at_1"], 0)

    def test_partial_extra_and_dirty_snapshots_do_not_stop(self):
        edits = list(self.edits())
        extra = ["edit", "src/caller.ts", 3, "archive", "persist"]
        with (
            self.worker() as job,
            patch.object(public.Rename, "run", return_value="warm"),
        ):
            for actions in (edits[:-1], [extra, *edits]):
                row, _ = self.attempt(job, "rg", [*actions, ["done", []]])
                self.assertEqual(row["status"], "wrong")
                self.assertFalse(row["files_exact"])
                self.assertEqual(row["manual_completion"], "explicit")
            with patch.object(
                public.Rename,
                "warm",
                side_effect=lambda: (job.root / "theme.ts").write_text("extra"),
            ):
                row, _ = self.attempt(job, "agent", [*edits, TimeoutError()])
            self.assertEqual(row["status"], "infrastructure_error")
            self.assertFalse(row["files_exact"])
            self.assertIsNone(row["manual_completion"])
            self.assertIsNone(row["total_tokens"])

    def test_failed_edit_cannot_complete_even_if_it_wrote_exact_bytes(self):
        invoke = public.Rename.invoke

        def fail_after_write(tools, *action):
            result = invoke(tools, *action)
            if tools.overlay == tools.expected:
                raise OSError()
            return result

        with (
            self.worker() as job,
            patch.object(public.Rename, "run", return_value="warm"),
            patch.object(public.Rename, "invoke", fail_after_write),
        ):
            row, _ = self.attempt(job, "rg", self.edits())
        self.assertTrue(row["files_exact"])
        self.assertIsNone(row["manual_completion"])
        self.assertEqual(row["status"], "infrastructure_error")
        self.assertEqual(row["error_stage"], "tool")
        self.assertEqual(row["calls"][-1], ["<failed>"])

    def test_oracle_errors_and_final_recheck_override_early_match(self):
        with (
            self.worker() as job,
            patch.object(public.Rename, "run", return_value="warm"),
        ):
            for checks, status in (
                ([False, False, OSError(), True], "infrastructure_error"),
                ([False, False, True, False], "wrong"),
                ([False, False, True, OSError()], "infrastructure_error"),
            ):
                with patch.object(public.Rename, "exact", side_effect=checks) as exact:
                    row, _ = self.attempt(job, "rg", self.edits())
                self.assertEqual(exact.call_count, 4)
                self.assertEqual(row["status"], status)
                self.assertFalse(row["strict"])
                if status == "infrastructure_error":
                    self.assertEqual(row["error_stage"], "exact")

    def test_legacy_manual_exact_requires_submission_and_keeps_failures(self):
        with (
            self.worker() as job,
            patch.object(public.Rename, "run", return_value="candidate") as run,
        ):
            actions = [["find", "archive"], *self.edits(), ["read", "src/caller.ts", 2]]
            ok, inputs = self.attempt(
                job, "agent", [*actions, ["done", []]], auto_complete=False
            )
            self.assertEqual(ok["manual_completion"], "explicit")
            self.assertFalse(ok["auto_complete"])
            self.assertIn("2:persist()", inputs[-1])
            self.assertIn("// archive()", inputs[-1])
            self.assertEqual(run.call_args.args[0][-2:], ["--task", "rename"])
            self.assertTrue(
                ok["model_completed"] and ok["files_exact"] and ok["strict"]
            )
            bad, _ = self.attempt(
                job,
                "agent",
                [
                    *actions,
                    ["edit", "src/caller.ts", 3, "archive", "persist"],
                    ["done", []],
                ],
                auto_complete=False,
            )
            self.assertTrue(bad["model_completed"])
            self.assertFalse(bad["files_exact"])
            self.assertEqual(bad["status"], "wrong")
            last, _ = self.attempt(
                job,
                "rg",
                [*self.edits(), *[["read", "src/orders.ts", 1]] * 9],
                auto_complete=False,
            )
            self.assertTrue(last["files_exact"])
            self.assertFalse(last["model_completed"])
            self.assertEqual(last["status"], "turn_limit")
            self.assertEqual(
                public.bench.summarize([ok, bad, last])[
                    "tokens_per_success_including_failures"
                ],
                75,
            )
            missing, _ = self.attempt(job, "rg", [["rg", "archive"], TimeoutError()])
            self.assertIsNone(missing["total_tokens"])
            self.assertEqual(missing["requests"][0]["total_tokens"], 3)

    def test_no_blind_approval(self):
        with self.worker() as job:
            with patch.object(
                public.Rename, "run", return_value=json.dumps(PLAN)
            ) as run:
                for actions in [
                    [["apply"]],
                    [["edit", "src/orders.ts", 1, "archive", "persist"]],
                    [PREVIEW, ["apply", "forged"]],
                    [PREVIEW, ["done", []]],
                    [PREVIEW, PREVIEW],
                ]:
                    row, _ = self.attempt(job, "native", actions)
                    self.assertFalse(row["model_completed"])
                    self.assertNotEqual(row["status"], "pass")
                self.assertEqual(
                    sum("--apply" in c.args[0] for c in run.call_args_list), 0
                )
            for plan in [
                dict(PLAN, token=None),
                dict(PLAN, result={}),
                dict(
                    PLAN,
                    review={
                        "locations": {"src/orders.ts": ["1:17"], "theme.ts": ["1:1"]}
                    },
                ),
                dict(PLAN, warnings="x" * public.CAP),
            ]:
                with patch.object(public.Rename, "run", return_value=json.dumps(plan)):
                    row, _ = self.attempt(job, "native", [PREVIEW])
                    self.assertEqual(row["status"], "workflow_failure")

    def test_scoped_search_and_native_plan(self):
        with self.worker() as job:
            manual = public.Rename(job, CASE, "agent", "agent")
            with patch.object(
                manual,
                "run",
                return_value='"theme.ts"\n #1 secret\n"src/orders.ts"\n #2 ok',
            ):
                result = manual.ast("find", "archive")
                self.assertIn("ok", result)
                self.assertNotIn("secret", result)
            with patch.object(
                manual, "run", return_value="theme.ts:1:secret\nsrc/orders.ts:1:ok"
            ):
                self.assertEqual(manual.grep("archive"), "src/orders.ts:1:ok")
            plan = (
                'archive → persist · edits=2 files=2\ndefinition "src/orders.ts":1:17\n'
                f'"src/orders.ts" 1:17\n"theme.ts" 1:9\nToken: {TOKEN}\n'
            )
            with patch.object(public.Rename, "run", return_value=plan) as run:
                row, _ = self.attempt(
                    job, "native", [PREVIEW, ["apply"]], preview_format="agent"
                )
                self.assertEqual(row["error"], "outside_scope")
                self.assertFalse(
                    any("--apply" in call.args[0] for call in run.call_args_list)
                )

    def test_verified_apply_and_byte_oracle_are_independent(self):
        with self.worker() as job:
            for verification, extra, status in [
                (VERIFIED, False, "pass"),
                (VERIFIED, True, "wrong"),
                ({}, False, "workflow_failure"),
            ]:

                def run(args, extra=extra, verification=verification):
                    if "definitions" in args:
                        return "warm"
                    if "--preview" in args:
                        self.assertEqual(args[-2:], ["--format", "agent"])
                        return (
                            'archive → persist · edits=3 files=2\ndefinition "src/orders.ts":1:17\n'
                            f'"src/orders.ts" 1:17\n"src/caller.ts" 1:9 2:1\nToken: {TOKEN}\n'
                        )
                    self.assertEqual(args[-3:], ["--apply", TOKEN, "--json"])
                    for path, data in public.oracle(CASE, job).items():
                        (job.root / path).write_bytes(data)
                    if extra:
                        (job.root / "theme.ts").write_text("extra")
                    return json.dumps(verification)

                with patch.object(public.Rename, "run", side_effect=run):
                    row, inputs = self.attempt(
                        job, "native", [PREVIEW, ["apply"]], preview_format="agent"
                    )
                self.assertIn("edits=3", inputs[1])
                self.assertEqual(row["model_calls"], 2)
                self.assertEqual(row["total_tokens"], 6)
                self.assertTrue(row["model_completed"])
                self.assertFalse(row["auto_complete"])
                self.assertIsNone(row["manual_completion"])
                self.assertEqual(row["apply_verified"], bool(verification))
                self.assertEqual(row["files_exact"], not extra)
                self.assertEqual(row["status"], status)
                job.pristine()
                self.assertEqual(
                    (job.root / CASE["origin"]).read_bytes(),
                    (self.source / CASE["origin"]).read_bytes(),
                )

    @unittest.skipUnless(
        os.environ.get("TEST_BIN"), "set TEST_BIN for real offline CLI/LSP"
    )
    def test_real_tools_with_scripted_decisions(self):
        with self.worker() as job:
            for mode in ("agent", "rg", "native", "native"):
                actions = (
                    [PREVIEW, ["apply"]]
                    if mode == "native"
                    else [
                        ["rg" if mode == "rg" else "find", "archive"],
                        *self.edits(),
                        ["done", []],
                    ]
                )
                row, inputs = self.attempt(
                    job, mode, actions, preview_format=os.getenv("TEST_FORMAT", "json")
                )
                self.assertEqual(row["status"], "pass", row)
                self.assertIn("caller.ts", inputs[1])
                self.assertEqual(row["strict"], mode == "native")
                job.pristine()
