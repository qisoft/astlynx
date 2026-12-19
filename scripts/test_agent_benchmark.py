"""Offline regression tests. No credentials, models or unreleased binaries."""

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from typing import ClassVar
from unittest.mock import Mock, patch

import agent_benchmark as bench
import benchmark_providers as api
import benchmark_session as cli
from benchmark_tools import REGIMES, Tools


def codex(text):
    return {
        "status": "completed",
        "output": [{"type": "message", "content": [{"type": "output_text", "text": text}]}],
        "usage": {
            "input_tokens": 10,
            "input_tokens_details": {"cached_tokens": 4},
            "output_tokens": 5,
            "total_tokens": 15,
        },
    }


def claude(text):
    return {
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": text}],
        "usage": {
            "input_tokens": 10,
            "cache_read_input_tokens": 5,
            "cache_creation_input_tokens": 3,
            "output_tokens": 2,
        },
    }


class ProtocolTests(unittest.TestCase):
    def test_exact_oracle_and_isolation(self):
        for name in bench.NAMES.values():
            with bench.project("unused", "rg", "rename", name, "plain") as t:
                root = t.root
                self.assertFalse(bench.verify(root, name, "rename", []))
                self.assertFalse(bench.verify(root, name, "references", ["checkout.ts:3"]))
                sites = ["retry.ts:3", "checkout.ts:3"]
                self.assertTrue(bench.verify(root, name, "references", sites))
                for extra in ["theme.ts:2", "checkout.ts:3", "entry.ts:9"]:
                    self.assertFalse(bench.verify(root, name, "references", sites + [extra]))
                for action in bench.replay(t):
                    if action[0] == "edit":
                        t.invoke(*action)
                self.assertTrue(bench.verify(root, name, "rename", []))
                (root / "extra.ts").touch()
                self.assertFalse(bench.verify(root, name, "rename", []))
                (root / "extra.ts").unlink()
                t.invoke("edit", "entry.ts", 9, name, "persistOrder")
                self.assertFalse(bench.verify(root, name, "rename", []))
                self.assertFalse(bench.verify(root, name, "locate", ["orders.ts:2"]))
            self.assertFalse(root.exists())
            with bench.project("unused", "rg", "rename", name, "plain") as fresh:
                self.assertTrue(bench.verify(fresh.root, name, "locate", ["orders.ts:2"]))

    @patch.object(Tools, "run", return_value="{}")
    def test_first_action_precedes_edits_and_reads(self, _run):
        for regime, action in [("adaptive", ["route"]), ("astlynx-first", ["definitions", "save"])]:
            with bench.project("bin", regime, "rename", "save", "plain") as t:
                with self.assertRaises(ValueError):
                    t.invoke("edit", "orders.ts", 2, "save", "persistOrder")
                with self.assertRaises(ValueError):
                    t.invoke("read", "orders.ts")
                t.invoke(*action)
                self.assertIn("save", t.invoke("read", "orders.ts"))
                t.invoke("edit", "orders.ts", 2, "save", "persistOrder")

    def test_capabilities(self):
        for regime, allowed in REGIMES.items():
            with bench.project("unused", regime, "references", "save", "plain") as t:
                if t.first:
                    with self.assertRaises(ValueError):
                        t.invoke("read", "orders.ts")
                else:
                    self.assertIn("save", t.invoke("read", "orders.ts"))
                with self.assertRaises(ValueError):
                    t.invoke("edit", "orders.ts", 2, "save", "updated")
                self.assertNotIn("OPENAI_API_KEY", t.env)
                for action in [
                    ["shell", "whoami"],
                    ["read", "../orders.ts"],
                    ["edit", "/tmp/file", 1, "save", "x"],
                    ["edit", "orders.ts", 2, "save", "x()"],
                    ["edit", "orders.ts", 0, "save", "x"],
                ]:
                    with self.assertRaises(ValueError):
                        t.invoke(*action)
                for op in set(REGIMES["adaptive"]) - set(allowed):
                    with self.assertRaises(ValueError):
                        t.invoke(op, "save")
                if t.first:
                    with self.assertRaises(ValueError):
                        t.invoke("rg", "save")
                if "rg" in allowed and not t.first:
                    with self.assertRaises(ValueError):
                        t.invoke("rg", "--pre=bad")

    @patch.object(Tools, "run", return_value="{}")
    def test_routing_and_context_argv(self, run):
        for task in bench.TASKS:
            for context in ["plain", "0", "2"]:
                with bench.project("bin", "adaptive", task, "save", context) as t:
                    t.invoke("route")
                    run.assert_called_with(
                        ["bin", "route", str(t.root), "save", "--task", task, "--json"]
                    )
                    with self.assertRaises(ValueError):
                        t.invoke("route")
                    for op in ("references", "callers", "impact"):
                        t.invoke(op, "save")
                        flags = [] if context == "plain" else ["--context", context]
                        run.assert_called_with(["bin", op, str(t.root), "save", *flags, "--json"])
                    t.invoke("rg", "save")

    @patch.object(Tools, "run", return_value='{"items":[]}')
    def test_ignored_context_is_not_a_comparison(self, _run):
        args = bench.parse(["--regime", "astlynx", "--context", "plain", "0", "2"])
        with self.assertRaisesRegex(ValueError, "unverified context"):
            bench.preflight(args)

    @patch.object(Tools, "run")
    def test_context_probe_accepts_distinct_outputs(self, run):
        run.side_effect = [
            '{"items":[{"line":3}]}',
            '{"items":[{"source":"return archiveOrder(42)"}]}',
            '{"items":[{"source":["export function checkout() {","return archiveOrder(42)"]}]}',
            "stopped",
        ]
        bench.preflight(bench.parse(["--regime", "astlynx", "--context", "plain", "0", "2"]))

    @patch.object(Tools, "semantic", return_value="[]")
    @patch.object(Tools, "run", return_value="{}")
    @patch.object(api, "request", side_effect=AssertionError)
    def test_scripted_matrix(self, request, run, semantic):
        args = bench.parse([])
        for regime in REGIMES:
            for task in bench.TASKS:
                for naming in bench.NAMES:
                    for start in ("cold", "warm"):
                        row = bench.attempt(args, regime, task, naming, start, "plain", 1)
                        self.assertEqual(row["status"], "pass")
                        if task == "rename":
                            expected = "auto" if regime in ("rg", "astlynx") else "explicit"
                            self.assertEqual(row["manual_completion"], expected, regime)
                        self.assertEqual(row["reads"], 1)
                        self.assertEqual(row["tool_calls"], len(row["calls"]))
                        self.assertIsNone(row["total_tokens"])
        request.assert_not_called()
        semantic.assert_any_call("find_symbol", "save")
        run.assert_called()

    @patch.object(Tools, "run", return_value="{}")
    def test_protocol_five_repeats_are_grouped_per_task(self, _run):
        args = bench.parse(
            [
                "--trials",
                "5",
                "--task",
                "locate",
                "references",
                "--start",
                "cold",
                "--naming",
                "unique",
            ]
        )
        output = io.StringIO()
        with patch.object(bench, "parse", return_value=args), contextlib.redirect_stdout(output):
            bench.main()
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual(rows[0]["protocol"], 5)
        self.assertEqual(rows[0]["transport"], "replay")
        for task in args.task:
            cases = [row for row in rows if row.get("task") == task]
            self.assertEqual(sorted(row["trial"] for row in cases[:-1]), [1, 2, 3, 4, 5])
            self.assertEqual(cases[-1]["successes"], 5)
            self.assertEqual(cases[-1]["attempts"], 5)

    @patch.dict(os.environ, {"ANTHROPIC_API_KEY": "fixture"}, clear=True)
    def test_opt_in(self):
        with contextlib.redirect_stderr(io.StringIO()):
            for argv in (
                ["--live"],
                ["--provider", "claude", "--model", "test"],
                ["--provider", "codex", "--live", "--model", "test"],
            ):
                with self.assertRaises(SystemExit):
                    bench.parse(argv)


class SessionTests(unittest.TestCase):
    # Exercise actual pipes and process teardown without a provider binary or login.
    FAKE = r"""
import json, os, sys
assert not os.listdir()
assert not set(os.environ).intersection({"OPENAI_API_KEY", "ANTHROPIC_API_KEY"})
def emit(**event):
    print(json.dumps(event), flush=True)
if "claude" in sys.argv[0]:
    assert os.environ["USER"] == "benchmark-user"
else:
    assert "USER" not in os.environ
if sys.argv[1] == "auth":
    emit(authMethod="claude.ai")
    sys.exit(0)
n = 0
actions = iter(['["read","orders.ts"]', '["done",["orders.ts:2"]]'])
for line in sys.stdin:
    msg = json.loads(line)
    if "method" in msg:
        assert "shell_tool" in sys.argv and "hooks" in sys.argv
        method = msg["method"]
        if method == "initialized":
            continue
        if method != "turn/start":
            if method == "thread/start":
                assert msg["params"]["ephemeral"] and msg["params"]["sandbox"] == "read-only"
                assert "own line" in msg["params"]["baseInstructions"]
            emit(id=msg["id"], result=dict(account=dict(type="chatgpt"), thread=dict(id="t"), model="m"))
            continue
        assert msg["params"]["threadId"] == "t"
        text = msg["params"]["input"][0]["text"]
        turn = dict(id=str(msg["id"]), status="completed")
        emit(id=msg["id"], result=dict(turn=turn))
        emit(method="item/completed", params=dict(threadId="t", turnId="other", item=dict(type="agentMessage", text="bad")))
        n += 1
        for _ in range(2):
            emit(method="thread/tokenUsage/updated", params=dict(threadId="t", turnId=turn["id"],
                 tokenUsage=dict(total=dict(inputTokens=10*n, outputTokens=5*n,
                                            cachedInputTokens=4*n, reasoningOutputTokens=n))))
        emit(method="item/completed", params=dict(threadId="t", item=dict(type="agentMessage", text=next(actions))))
        emit(method="turn/completed", params=dict(threadId="t", turn=turn))
    else:
        assert "--restricted" in sys.argv and "--no-session-persistence" in sys.argv
        assert sys.argv[sys.argv.index("--tools")+1] == ""
        assert "own line" in sys.argv[sys.argv.index("--system-prompt")+1]
        text = msg["message"]["content"]
        emit(type="system", subtype="init", tools=[], mcp_servers=[])
        emit(type="result", session_id="s", result=next(actions), num_turns=1, is_error=False,
             stop_reason="end_turn", modelUsage={"m":{}}, usage=dict(input_tokens=6,
             output_tokens=5, cache_creation_input_tokens=1, cache_read_input_tokens=3))
    if "Rejected response" in text:
        assert "No action was executed" in text and "own line" in text
    elif "export function" in text:
        assert "Allowed navigation" not in text and "Work in" not in text
    else:
        assert "Allowed navigation" in text and "own line" in text
"""

    def args(self, provider):
        return bench.parse(["--live", "--transport", "cli", "--provider", provider, "--model", "m"])

    @patch.dict(os.environ, {"OPENAI_API_KEY": "unused", "ANTHROPIC_API_KEY": "unused"})
    @patch.object(api, "request", side_effect=AssertionError)
    def test_persistent_session_and_fresh_trials(self, _request):
        with tempfile.TemporaryDirectory() as path:
            for provider in api.KEYS:
                binary = Path(path) / provider
                binary.write_text(f"#!{sys.executable}\n" + self.FAKE)
                binary.chmod(0o700)
                with patch.dict(
                    os.environ, {"PATH": path, "CODEX_HOME": path, "USER": "benchmark-user"}
                ):
                    for trial in (1, 2):
                        row = bench.attempt(
                            self.args(provider), "rg", "locate", "unique", "cold", "plain", trial
                        )
                        self.assertEqual(row["status"], "pass", row)
                        self.assertEqual(row["model_calls"], 2)
                        self.assertEqual(row["total_tokens"], 30)
                        self.assertEqual(row["cache_read_tokens"], 8 if provider == "codex" else 6)
                        self.assertEqual(
                            row["uncached_input_tokens"], 12 if provider == "codex" else 14
                        )
                        self.assertEqual(
                            row["reasoning_tokens"], 2 if provider == "codex" else None
                        )
                        self.assertEqual(row["requests"][1]["model"], "m")
                        self.assertIsNone(row["cost_usd"])

    def scripted_cli(self, provider, first, last='["done",["orders.ts:2"]]'):
        stub = self.FAKE.replace('["read","orders.ts"]', first).replace(
            '["done",["orders.ts:2"]]', last
        )
        with tempfile.TemporaryDirectory() as path:
            binary = Path(path) / provider
            binary.write_text(f"#!{sys.executable}\n" + stub)
            binary.chmod(0o700)
            with patch.dict(
                os.environ, {"PATH": path, "CODEX_HOME": path, "USER": "benchmark-user"}
            ):
                return bench.attempt(
                    self.args(provider), "rg", "locate", "unique", "cold", "plain", 1
                )

    def test_cli_extracts_one_command_without_extra_requests(self):
        for provider in api.KEYS:
            row = self.scripted_cli(
                provider,
                r'Checking the source.\n["read","orders.ts"]\nOne file.',
                r'Found it.\n```json\nACTION: ["done",["orders.ts:2"]]\n```',
            )
            self.assertEqual(row["status"], "pass", row)
            self.assertEqual(row["calls"], [["read", "orders.ts"]])
            self.assertEqual(row["model_calls"], 2)
            self.assertEqual(row["total_tokens"], 30)
            self.assertEqual(row["action_errors"], [])
            self.assertEqual(row["corrections"], 0)
            self.assertEqual(row["fenced_turns"], 1)
            self.assertEqual(row["extracted_turns"], 2)
            self.assertFalse(row["strict"])
            self.assertNotIn("Checking the source", json.dumps(row))

    def test_cli_correction_keeps_session_and_both_usage_records(self):
        for provider in api.KEYS:
            for first, cause in (
                ('{"action":"read"}', "expected_array"),
                (r'Checking.\n["read","orders.ts"]\n["done",[]]', "invalid_json"),
            ):
                row = self.scripted_cli(provider, first)
                self.assertEqual(row["status"], "pass", row)
                self.assertEqual(row["calls"], [])
                self.assertEqual(row["action_errors"][0]["cause"], cause)
                self.assertEqual(row["extracted_turns"], 0)
                self.assertEqual(row["corrections"], 1)
                self.assertEqual([r["total_tokens"] for r in row["requests"]], [15, 15])
                self.assertFalse(row["strict"])

    def test_session_change_and_cli_failure(self):
        stream = Mock()
        result = dict(
            claude(""),
            type="result",
            modelUsage={"m": {}},
            result="[]",
            is_error=False,
            num_turns=1,
        )
        stream.receive.side_effect = [dict(result, session_id=s) for s in ("first", "different")]
        decide = cli.claude(stream)
        self.assertEqual(decide("first", {}, None), "[]")
        with self.assertRaises(RuntimeError):
            decide("second", {}, None)
        with patch.object(bench, "session", side_effect=TimeoutError):
            row = bench.attempt(self.args("codex"), "rg", "locate", "unique", "cold", "plain", 1)
        self.assertEqual(row["status"], "infrastructure_error")
        self.assertEqual(row["model_calls"], 0)
        self.assertEqual(row["total_tokens"], 0)

    def test_incomplete_codex_counters_are_observations_only(self):
        for error, event in [(TimeoutError, TimeoutError()), (TypeError, {"params": None})]:
            stream = Mock()
            stream.rpc.side_effect = [
                {},
                {"account": {"type": "chatgpt"}},
                {"thread": {"id": "t"}, "model": "m"},
                {"turn": {"id": "v"}},
            ]
            usage = {"total": {"totalTokens": 21}}
            stream.receive.side_effect = [
                {
                    "method": "thread/tokenUsage/updated",
                    "params": {"threadId": "t", "tokenUsage": usage},
                },
                event,
            ]
            record = api.usage("codex", {})
            with self.assertRaises(error):
                cli.codex(stream, "m", "/tmp")("task", record, None)
            self.assertIsNone(record["total_tokens"])
            self.assertEqual(record["observed_usage"], usage)

    def test_claude_session_cost_counted_once(self):
        stream = Mock()
        stream.receive.side_effect = [
            dict(
                claude(""),
                type="result",
                session_id="s",
                result="[]",
                num_turns=1,
                is_error=False,
                total_cost_usd=cost,
            )
            for cost in (0.07, 0.09)
        ]
        decide = cli.claude(stream)
        records = [{}, {}]
        for record in records:
            decide("step", record, None)
        self.assertAlmostEqual(records[0]["cost_usd"], 0.07)
        self.assertAlmostEqual(records[1]["cost_usd"], 0.02)

    def test_refuse_unexpected_tools_and_preserve_usage(self):
        stream = Mock()
        stream.rpc.side_effect = [
            {},
            {"account": {"type": "chatgpt"}},
            {"thread": {"id": "t"}, "model": "m"},
            {"turn": {"id": "v"}},
        ]
        stream.receive.side_effect = [
            {"method": method, "params": {"threadId": "t", **params}}
            for method, params in [
                ("item/started", {"item": {"type": "commandExecution"}}),
                ("thread/tokenUsage/updated", {"tokenUsage": {"total": {"totalTokens": 21}}}),
                ("turn/completed", {"turn": {"id": "v", "status": "completed"}}),
            ]
        ]
        record = {}
        with self.assertRaises(RuntimeError):
            cli.codex(stream, "m", "/tmp")("task", record, None)
        self.assertEqual(record["total_tokens"], 21)
        stream.receive.side_effect = [{"type": "system", "subtype": "init", "tools": ["Read"]}]
        with self.assertRaises(RuntimeError):
            cli.claude(stream)("task", {}, None)

    @patch("subprocess.Popen", side_effect=AssertionError)
    def test_no_implicit_cli_or_public_dataset(self, _popen):
        with contextlib.redirect_stderr(io.StringIO()):
            for flags in (
                ["--transport", "cli"],
                ["--transport", "cli", "--provider", "claude", "--model", "m"],
                ["--rename-mode", "native"],
            ):
                with self.assertRaises(SystemExit):
                    bench.parse(flags)
        with self.assertRaises(ValueError), cli.session("codex", "m"):
            self.fail()
        with (
            bench.project("unused", "rg", "locate", "save", "plain") as tools,
            self.assertRaises(ValueError),
        ):
            bench.public_attempt(
                tools,
                self.args("codex"),
                public_repo="",
                commit="a" * 40,
                case_id="find",
                trial=1,
                start="cold",
                task_prompt="test",
                verifier=bench.verify,
            )

    def test_public_adapter_and_utf8_accounting(self):
        with bench.project("unused", "rg", "locate", "save", "plain") as tools:
            # U+00E9 encodes as two UTF-8 bytes.
            payload = "\u00e9abc"
            tools.invoke = Mock(return_value=payload)

            def run(ok):
                decide = Mock(side_effect=['["read","orders.ts"]', '["done",[]]'])
                with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                    row = bench.public_attempt(
                        tools,
                        self.args("claude"),
                        public_repo="example/public",
                        commit="a" * 40,
                        case_id="find",
                        trial=1,
                        start="cold",
                        task_prompt="public task",
                        verifier=lambda root, name, task, answer: ok,
                    )
                self.assertEqual(decide.call_args.args[0], payload)
                self.assertEqual(row["tool_outputs"], [{"bytes": 5, "tokens_estimate": 2}])
                self.assertEqual(row["case_id"], "find")
                return row

            summary = bench.summarize([run(True), run(False)])
            spend = summary["per_success_including_failures"]
            self.assertEqual(spend["tool_output_bytes"], 10)
            self.assertEqual(spend["tool_output_tokens_estimate"], 4)
            self.assertEqual(spend["reads"], 2)
            self.assertIsNone(spend["input_tokens"])

    def test_public_driver_retains_windowed_reads_and_custom_actions(self):
        with bench.project("unused", "rg", "locate", "save", "plain") as tools:
            tools.invoke = Mock(return_value="result")
            decide = Mock(side_effect=["[]", '["find","save"]', '["read","a.ts",7]', '["done",[]]'])
            args = self.args("codex")
            args.malformed_dir = tools.root.parent / "diagnostics"
            with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                row = bench.public_attempt(
                    tools,
                    args,
                    public_repo="example/public",
                    commit="a" * 40,
                    case_id="find",
                    trial=1,
                    start="cold",
                    task_prompt="public task",
                    verifier=lambda *_: True,
                )
            file = args.malformed_dir / row["action_errors"][0]["file"]
            self.assertEqual(file.read_text(), "[]")
            self.assertIn('["done",[]]', decide.call_args_list[0].args[0])
            self.assertEqual(row["protocol"], 5)
            self.assertEqual(row["status"], "pass")
            self.assertFalse(row["strict"])
            self.assertEqual(row["calls"], [["find", "save"], ["read", "a.ts", 7]])

    def test_hybrid_apply_cannot_bypass_the_public_verifier(self):
        with bench.project("unused", "rg", "rename", "save", "plain") as tools:
            tools.rename_mode = "hybrid"
            tools.verified = True
            tools.invoke = Mock(return_value="verified")
            verifier = Mock(return_value=False)
            decide = Mock(return_value='["apply"]')
            with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                row = bench.public_attempt(
                    tools, self.args("codex"), public_repo="example/public", commit="a" * 40,
                    case_id="rename", trial=1, start="cold", task_prompt="public task",
                    verifier=verifier, exact=lambda: True,
                )
            verifier.assert_called_once_with(tools.root, "save", "rename", ["apply"])
            self.assertEqual(row["status"], "wrong")
            self.assertFalse(row["strict"])

    def test_public_rename_requires_exact_files_and_valid_submission(self):
        with bench.project("unused", "rg", "rename", "save", "plain") as tools:
            for answer, exact, expected in [
                (["a.ts:1"], True, "pass"),
                (None, True, "invalid_action"),
                ([], False, "wrong"),
                ([], OSError(), "infrastructure_error"),
            ]:
                decide = Mock(return_value=json.dumps(["done", answer]))
                with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                    row = bench.public_attempt(
                        tools,
                        self.args("codex"),
                        public_repo="example/public",
                        commit="a" * 40,
                        case_id="rename",
                        trial=1,
                        start="cold",
                        task_prompt="public rename",
                        verifier=lambda *_: True,
                        exact=Mock(side_effect=[exact]),
                    )
                self.assertEqual(row["status"], expected)
                self.assertEqual(row["model_calls"], 2 if answer is None else 1)

    def test_public_adapter_preserves_custom_submission_requirements_by_default(self):
        with bench.project("unused", "rg", "rename", "save", "plain") as tools:
            tools.invoke = Mock(return_value="edited")
            decide = Mock(side_effect=['["edit","orders.ts",2,"save","new"]', '["done",[]]'])
            exact = Mock(return_value=True)
            verifier = Mock(return_value=False)
            with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                row = bench.public_attempt(
                    tools,
                    self.args("codex"),
                    public_repo="example/public",
                    commit="a" * 40,
                    case_id="custom",
                    trial=1,
                    start="cold",
                    task_prompt="public rename",
                    verifier=verifier,
                    exact=exact,
                )
            self.assertEqual(row["status"], "wrong")
            self.assertEqual(row["manual_completion"], "explicit")
            verifier.assert_called_once()
            exact.assert_called_once()

    preview = json.dumps(
        {
            "token": "a" * 64,
            "outcome": "approval_required",
            "result": {"changes": {"orders.ts": [{}]}},
        }
    )
    verified: ClassVar[dict] = {
        "outcome": "verified",
        "changed": ["orders.ts", "checkout.ts", "retry.ts"],
        "verification": {"matches_plan": True, "failed": []},
    }

    @patch.object(Tools, "run", return_value=preview)
    def test_native_rename_separate_from_manual(self, run):
        with bench.project("bin", "astlynx", "rename", "save", "plain") as tools:
            with self.assertRaises(ValueError):
                tools.invoke("preview", "save", "orders.ts")
            tools.rename_mode = "native"
            for action in (
                ["apply"],
                ["edit", "orders.ts", 2, "save", "persistOrder"],
                ["preview", "../orders.ts", 2, 17],
                ["preview", "save", "../orders.ts"],
                ["preview", "other", "orders.ts"],
            ):
                with self.assertRaises(ValueError):
                    tools.invoke(*action)
            self.assertNotIn("token", tools.invoke("preview", "orders.ts", 2, 17))
            rename = ["bin", "rename", str(tools.root)]
            run.assert_called_with([*rename, "orders.ts", "2", "17", "persistOrder", "--json"])
            run.return_value = "{}"
            with self.assertRaises(RuntimeError):
                tools.invoke("preview", "save", "orders.ts")
            with self.assertRaises(ValueError):
                tools.invoke("apply")
            run.return_value = self.preview
            self.assertNotIn("token", tools.invoke("preview", "save", "orders.ts"))
            run.assert_called_with(
                [*rename, "save", "persistOrder", "--preview", "--from", "orders.ts", "--json"]
            )
            with self.assertRaises(ValueError):
                tools.invoke("apply", "user-supplied")
            run.return_value = json.dumps(self.verified)
            tools.invoke("apply")
            run.assert_called_with(["bin", "apply", str(tools.root), "a" * 64, "--json"])
            with self.assertRaises(ValueError):
                tools.invoke("apply")

    def test_native_model_decisions_accept_symbol_preview_and_end_on_apply(self):
        for corrected in (False, True):
            with (
                self.subTest(corrected=corrected),
                patch.object(
                    Tools, "run", side_effect=[self.preview, json.dumps(self.verified), ""]
                ),
                bench.project("bin", "astlynx", "rename", "save", "plain") as tools,
            ):
                tools.rename_mode = "native"
                args = self.args("claude")
                args.turns = 2 + int(corrected)
                actions = ['["preview","save","orders.ts"]', '["apply"]']
                if corrected:
                    actions.insert(0, '["preview","save",false]')
                decide = Mock(side_effect=actions)
                with patch.object(bench, "session", return_value=contextlib.nullcontext(decide)):
                    row = bench.evaluate(tools, args, 1, "cold", exact=lambda: True)
                self.assertEqual(row["status"], "pass", row)
                self.assertEqual(row["strict"], not corrected)
                self.assertEqual(row["tool_calls"], 2)
                self.assertEqual(row["model_calls"], args.turns)
                self.assertEqual(row["corrections"], int(corrected))
                if corrected:
                    self.assertNotIn('["done"', decide.call_args_list[1].args[0])

    def test_native_rename_needs_verified_apply_and_exact_bytes_in_two_turns(self):
        args = bench.parse(
            ["--regime", "astlynx", "--task", "rename", "--rename-mode", "native", "--turns", "2"]
        )
        for report, correct, expected in [
            (self.verified, True, "pass"),
            (self.verified, False, "wrong"),
            ({}, True, "infrastructure_error"),
            (dict(self.verified, verification=None), True, "infrastructure_error"),
            (
                dict(self.verified, verification={"matches_plan": 1, "failed": []}),
                True,
                "infrastructure_error",
            ),
            (
                dict(self.verified, verification={"matches_plan": True, "failed": ["bad.ts"]}),
                True,
                "infrastructure_error",
            ),
        ]:
            with (
                self.subTest(report=report, correct=correct),
                patch.object(Tools, "run") as mock_run,
                bench.project("bin", "astlynx", "rename", "save", "plain") as tools,
            ):
                tools.rename_mode = "native"
                self.assertIn('["preview","save","orders.ts"]', bench.prompt(tools))
                actions = [["preview", "save", "orders.ts"], ["apply"]]
                self.assertEqual(list(bench.replay(tools)), actions)

                def run(cmd, correct=correct, report=report):
                    if cmd[1] == "stop":
                        return ""
                    if cmd[1] == "rename":
                        return self.preview
                    self.assertEqual(cmd[1], "apply")
                    if correct:
                        for path in ("orders.ts", "checkout.ts", "retry.ts"):
                            tools.file(path).write_text(
                                tools.sources[path].replace("save", "persistOrder")
                            )
                    return json.dumps(report)

                mock_run.side_effect = run
                row = bench.evaluate(tools, args, 1, "cold")
                self.assertEqual(row["calls"], actions)
                self.assertEqual(row["reads"], 0)
                self.assertEqual(len(row["tool_outputs"]), 2)
                self.assertEqual(row["files_exact"], correct)
                self.assertEqual(row["status"], expected)
                self.assertNotIn("answer", row)
                if expected == "pass":
                    self.assertTrue(row["apply_verified"])


class AccountingTests(unittest.TestCase):
    def test_provider_units_and_caches(self):
        rates = [3, 1, 4, 10]
        c = api.usage("claude", claude(""), rates)
        self.assertEqual(c["input_tokens"], 18)
        self.assertEqual(c["total_tokens"], 20)
        self.assertEqual(c["cost_usd"], 67 / 1e6)
        o = api.usage("codex", codex(""), [3, 1, 3, 10])
        self.assertEqual(o["total_tokens"], 15)
        self.assertEqual(o["cost_usd"], 72 / 1e6)
        self.assertIsNone(o["cache_write_tokens"])
        self.assertIsNone(api.usage("codex", codex(""))["cost_usd"])
        self.assertIsNone(api.usage("claude", {"usage": {"input_tokens": 3}})["total_tokens"])

    @patch("http.client.HTTPSConnection")
    def test_both_api_transports(self, connection):
        for provider, payload, endpoint in [
            ("codex", codex, "/v1/responses"),
            ("claude", claude, "/v1/messages"),
        ]:
            with patch.dict(os.environ, {api.KEYS[provider]: "fixture"}):
                response = connection.return_value.getresponse.return_value
                response.status = 200
                response.read.return_value = json.dumps(payload("action")).encode()
                result = api.request(provider, "model", [])
                self.assertEqual(api.decision(provider, result), "action")
                method, path, body, _ = connection.return_value.request.call_args.args
                self.assertEqual((method, path), ("POST", endpoint))
                self.assertNotIn("tools", json.loads(body))

    def run_stub(self, provider, responses, *options):
        args = bench.parse(["--action-corrections", "0", *options])
        args.live, args.model, args.transport = True, "stub", "api"
        args.provider = provider
        with patch.object(api, "request", side_effect=responses) as send:
            row = bench.attempt(args, "rg", "locate", "unique", "cold", "plain", 1)
            if len(responses) > 1 and not options:
                messages = send.call_args.args[2]
                self.assertIn("export function archiveOrder", messages[2]["content"])
            return row

    def test_api_feedback_usage_and_strict_score(self):
        for provider, payload, tokens in [("claude", claude, 20), ("codex", codex, 15)]:
            for raw, stage, cause in [
                ("malformed", "decode", "invalid_json"),
                ('Found it.\n["done",["orders.ts:2"]]', "decode", "invalid_json"),
                ('ACTION: ["done",["orders.ts:2"]]', "decode", "invalid_json"),
                ('ACTION:\n["done",["orders.ts:2"]]', "decode", "invalid_json"),
                ('["done",NaN]', "decode", "invalid_json"),
                ('["done",Infinity]', "decode", "invalid_json"),
                ('["done",[]] ["read","orders.ts"]', "decode", "trailing_data"),
                ('[["edit"],["apply"]]', "shape", "nested_actions"),
                ('{"action":"read"}', "shape", "expected_array"),
                ('["read",7]', "shape", "invalid_arguments"),
                ('["done",null]', "shape", "expected_site_list"),
            ]:
                args = bench.parse(["--turns", "2"])
                args.live, args.model, args.transport, args.provider = True, "stub", "api", provider
                responses = [payload(raw), payload('["done",["orders.ts:2"]]')]
                with patch.object(api, "request", side_effect=responses) as send:
                    row = bench.attempt(args, "rg", "locate", "unique", "cold", "plain", 1)
                messages = send.call_args.args[2]
                self.assertEqual(messages[1], {"role": "assistant", "content": raw})
                self.assertIn(cause, messages[2]["content"])
                self.assertEqual(
                    row["requests"][1]["visible_input_tokens_estimate"],
                    sum(bench.measure(m["content"])[1] for m in messages[:3]),
                )
                self.assertEqual(row["calls"], [])
                self.assertEqual(len(row["action_errors"]), 1)
                issue = row["action_errors"][0]
                self.assertEqual((issue["turn"], issue["stage"], issue["cause"]), (1, stage, cause))
                self.assertNotIn("file", issue)
                self.assertNotIn(raw, json.dumps(row))
                summary = bench.summarize([row])
                self.assertEqual(summary["strict_pass_at_1"], 0)
                self.assertEqual(summary["pass_at_1"], 1)
                self.assertEqual(summary["tokens_per_success_including_failures"], 2 * tokens)

    def test_correction_is_bounded_per_attempt_and_by_turns(self):
        for turns, expected in [(1, 1), (2, 2), (20, 2)]:
            row = self.run_stub(
                "codex",
                [codex("[]"), codex("bad")],
                "--turns",
                str(turns),
                "--action-corrections",
                "1",
            )
            self.assertEqual(row["model_calls"], expected)
            self.assertEqual(row["corrections"], expected - 1)
            self.assertEqual(row["total_tokens"], expected * 15)
            self.assertEqual(row["error"], "empty_array" if turns == 1 else "invalid_json")
            self.assertEqual(row["error_stage"], "shape" if turns == 1 else "decode")

    def test_provider_failure_codes_are_distinct_and_not_corrected(self):
        message = codex('["done",["orders.ts:2"]]')
        message["output"][0]["status"] = "incomplete"
        split = claude("[]")
        split["content"] *= 2
        for provider, payload, cause in [
            ("codex", message, "incomplete_message"),
            ("claude", dict(claude("[]"), error="private"), "provider_error"),
            ("claude", dict(claude("[]"), stop_reason="max_tokens"), "incomplete_response"),
            ("claude", split, "expected_one_provider_text_block"),
        ]:
            row = self.run_stub(provider, [payload], "--action-corrections", "1")
            self.assertEqual((row["error"], row["corrections"]), (cause, 0))
            self.assertEqual(row["status"], "invalid_response")
            self.assertNotIn("private", json.dumps(row))

    def test_no_correction_after_dispatch_or_provider_failure(self):
        with patch.object(Tools, "invoke", side_effect=ValueError("after write")) as invoke:
            row = self.run_stub(
                "claude",
                [claude('["edit","orders.ts",2,"old","new"]')],
                "--action-corrections",
                "1",
            )
            invoke.assert_called_once()
            self.assertEqual((row["error_stage"], row["model_calls"]), ("tool", 1))
            self.assertEqual(row["corrections"], 0)
        for provider, payload in [("codex", codex), ("claude", claude)]:
            split = payload("[]")
            blocks = split["output"] if provider == "codex" else split["content"]
            blocks.extend(blocks)
            for failure in [
                split,
                dict(payload("[]"), error="sensitive"),
                RuntimeError("sensitive"),
                json.JSONDecodeError("sensitive", "", 0),
            ]:
                row = self.run_stub(provider, [failure], "--action-corrections", "1")
                self.assertEqual((row["error_stage"], row["model_calls"]), ("provider", 1))
                self.assertEqual(row["action_errors"], [])
                self.assertNotIn("sensitive", json.dumps(row))

    @patch.dict(os.environ, {"OPENAI_API_KEY": "actual-credential"})
    def test_private_diagnostics_are_masked_bounded_and_optional(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "private"
            raw = (
                'bad actual-credential sk-proj-other Authorization: Bearer abc123 "password":"pass phrase xyz" '
                + "é" * 3000
            )
            row = self.run_stub("codex", [codex(raw)], "--malformed-dir", str(directory))
            issue = row["action_errors"][0]
            self.assertTrue(issue["truncated"])
            file = directory / issue["file"]
            self.assertEqual(file.stat().st_mode & 0o777, 0o600)
            self.assertLessEqual(file.stat().st_size, 4096)
            self.assertTrue(file.read_text().startswith("bad [REDACTED]"))
            for secret in ("actual-credential", "sk-proj-other", "abc123", "xyz"):
                self.assertNotIn(secret, file.read_text())
                self.assertNotIn(secret, json.dumps(row))
            failure = self.run_stub("codex", [codex("bad")], "--malformed-dir", str(file))
            self.assertEqual(failure["status"], "invalid_response")
            self.assertIn("log_error", failure["action_errors"][0])
            self.assertEqual(len(list(directory.iterdir())), 1)

    def test_bom_is_non_strict_and_multiple_arrays_never_dispatch(self):
        row = self.run_stub("claude", [claude('\ufeff["done",["orders.ts:2"]]')])
        self.assertEqual(row["status"], "pass")
        self.assertEqual(row["bom_turns"], 1)
        self.assertFalse(row["strict"])
        for raw in ('["apply"] ["apply"]', '[["apply"],["apply"]]', '["apply"]\n["done",[]]'):
            row = self.run_stub("codex", [codex(raw)])
            self.assertEqual(row["calls"], [])
            self.assertEqual(row["model_calls"], 1)
            self.assertEqual(len(row["action_errors"]), 1)

    def test_fenced_actions_and_strict_score(self):
        for opening in ("", "```json\n", "```\n"):
            response = opening + '["done",["orders.ts:2"]]\n```'
            row = self.run_stub("claude", [claude(response)])
            summary = bench.summarize([row])
            self.assertEqual(summary["fenced_turns"], 1)
            self.assertEqual(summary["strict_pass_at_1"], 0)
            self.assertEqual(summary["pass_at_1"], 1)
            self.assertEqual(row["model_calls"], 1)
        for raw in ("[]\n[]", 'prose ["done",[]]', "```json\n[]\n```\n[]\n```"):
            self.assertEqual(self.run_stub("codex", [codex(raw)])["status"], "invalid_response")

    def test_rename_scores_files_separately_from_submission(self):
        args = bench.parse(["--no-auto-complete"])
        args.live, args.model, args.transport = True, "stub", "api"
        args.provider = "claude"
        args.action_corrections = 0
        actions = [
            ["edit", path, line, "archiveOrder", "persistOrder"]
            for path, line in [
                ("orders.ts", 2),
                ("checkout.ts", 1),
                ("checkout.ts", 3),
                ("retry.ts", 1),
            ]
        ]
        for count, answer, status, strict in [
            (4, [], "pass", 1),
            (4, ["orders.ts:2"], "pass", 0),
            (3, [], "wrong", 0),
            (4, None, "invalid_action", 0),
        ]:
            responses = [claude(json.dumps(a)) for a in actions[:count] + [["done", answer]]]
            with patch.object(api, "request", side_effect=responses):
                row = bench.attempt(args, "rg", "rename", "unique", "cold", "plain", 1)
            self.assertEqual(row["files_exact"], count == 4)
            self.assertEqual(row["status"], status)
            self.assertEqual(row["manual_completion"], "explicit" if answer is not None else None)
            self.assertEqual(row["rename_report_mismatch"], bool(answer))
            self.assertEqual(bench.summarize([row])["strict_pass_at_1"], strict)
        args.turns = 4
        with patch.object(api, "request", side_effect=[claude(json.dumps(a)) for a in actions]):
            row = bench.attempt(args, "rg", "rename", "unique", "cold", "plain", 1)
        self.assertTrue(row["files_exact"])
        self.assertEqual(row["status"], "turn_limit")

    @patch.object(Tools, "run", return_value="candidate")
    def test_failed_final_recheck_preserves_auto_stop_and_usage(self, _run):
        args = bench.parse(["--turns", "4"])
        args.live, args.model, args.transport, args.provider = True, "stub", "api", "claude"
        for error in [KeyError(), IndexError(), TypeError()]:
            with bench.project("unused", "rg", "rename", "save", "plain") as tools:
                edits = [claude(json.dumps(a)) for a in bench.replay(tools) if a[0] == "edit"]
                with patch.object(api, "request", side_effect=edits):
                    exact = Mock(side_effect=[False, False, False, True, error])
                    row = bench.evaluate(tools, args, 1, "cold", exact=exact)
                self.assertEqual(row["manual_completion"], "auto")
                self.assertEqual(row["status"], "infrastructure_error")
                self.assertIsNone(row["files_exact"])
                self.assertEqual(row["total_tokens"], 80)
                self.assertFalse(row["strict"])

    def test_auto_completion_on_last_turn_counts_only_observed_decisions(self):
        args = bench.parse(["--turns", "5"])
        args.live, args.model, args.transport, args.provider = True, "stub", "api", "claude"
        with bench.project("unused", "rg", "rename", "save", "plain") as tools:
            edits = [a for a in bench.replay(tools) if a[0] == "edit"]
            responses = [claude("[]"), *[claude(json.dumps(a)) for a in edits]]
            with patch.object(api, "request", side_effect=responses):
                row = bench.evaluate(tools, args, 1, "cold")
        self.assertEqual(row["status"], "pass")
        self.assertTrue(row["files_exact"])
        self.assertEqual(row["manual_completion"], "auto")
        self.assertNotIn("answer", row)
        self.assertFalse(row["strict"])
        self.assertEqual(row["corrections"], 1)
        self.assertEqual(row["calls"], edits)
        self.assertEqual(row["model_calls"], 5)
        self.assertEqual(row["total_tokens"], 100)

    @patch.object(Tools, "close", side_effect=TimeoutError)
    @patch.object(Tools, "run", return_value="candidate")
    def test_auto_completion_does_not_hide_cleanup_failure(self, _run, _close):
        row = bench.attempt(bench.parse([]), "rg", "rename", "unique", "cold", "plain", 1)
        self.assertEqual(row["manual_completion"], "auto")
        self.assertEqual(row["status"], "infrastructure_error")
        self.assertEqual(row["cleanup_error"], "TimeoutError")
        self.assertTrue(row["files_exact"])

    def test_correction_after_successful_edits_never_replays_them(self):
        args = bench.parse(["--turns", "6", "--no-auto-complete"])
        args.live, args.model, args.transport, args.provider = True, "stub", "api", "claude"
        with bench.project("unused", "rg", "rename", "archiveOrder", "plain") as tools:
            edits = [a for a in bench.replay(tools) if a[0] == "edit"]
            responses = [claude(json.dumps(a)) for a in edits]
            responses += [claude(json.dumps([edits[-1], ["done", []]])), claude('["done",[]]')]
            with patch.object(api, "request", side_effect=responses):
                row = bench.evaluate(tools, args, 1, "cold")
        self.assertEqual(row["calls"], edits)
        self.assertEqual(row["status"], "pass")
        self.assertTrue(row["files_exact"])
        self.assertFalse(row["strict"])
        self.assertEqual(row["action_errors"][0]["turn"], 5)
        self.assertEqual(row["total_tokens"], 120)

    def test_malformed_provider_data_fails_only_one_attempt(self):
        for payload in [None, [], {"usage": [1]}, {"usage": {"total_tokens": "many"}}]:
            row = self.run_stub("codex", [payload])
            self.assertEqual(row["status"], "invalid_response")
            self.assertIsNone(row["total_tokens"])
            self.assertEqual(row["model_calls"], 1)

    @patch.object(Tools, "warm", side_effect=TimeoutError)
    def test_failed_warmup_does_not_hide_measured_spend(self, _warm):
        args = bench.parse([])
        args.provider = "codex"
        failed = bench.attempt(args, "rg", "locate", "unique", "warm", "plain", 1)
        self.assertEqual(failed["status"], "infrastructure_error")
        self.assertEqual(failed["cost_usd"], 0)
        self.assertEqual(failed["model_calls"], 0)
        success = self.run_stub("codex", [codex('["done",["orders.ts:2"]]')])
        self.assertEqual(
            bench.summarize([failed, success])["tokens_per_success_including_failures"], 15
        )

    def test_cost_per_verified_success_and_zero_denominator(self):
        payload = codex('["done",["orders.ts:2"]]')
        payload["usage"]["cost_usd"] = 0.125
        success = self.run_stub("codex", [payload])
        payload["output"][0]["content"][0]["text"] = "invalid"
        failed = self.run_stub("codex", [payload])
        self.assertIsNone(bench.summarize([failed])["per_success_including_failures"]["cost_usd"])
        result = bench.summarize([success, failed])["per_success_including_failures"]
        self.assertEqual(result["cost_usd"], 0.25)
        self.assertEqual(result["cache_read_tokens"], 8)
        self.assertEqual(result["total_tokens"], 30)

    def test_failed_attempts_and_missing_usage(self):
        success = self.run_stub(
            "codex", [codex('["read","orders.ts"]'), codex('["done",["orders.ts:2"]]')]
        )
        failure = self.run_stub("codex", [codex("invalid JSON")])
        self.assertEqual(failure["status"], "invalid_response")
        summary = bench.summarize([success, failure])
        self.assertEqual(summary["pass_at_1"], 0.5)
        self.assertEqual(summary["tokens_per_success"], 30)
        self.assertEqual(summary["tokens_per_success_including_failures"], 45)
        self.assertEqual(summary["all_attempts"]["cache_read_tokens"], 12)
        self.assertEqual(summary["model_calls"], 3)
        self.assertIsNone(bench.summarize([failure])["tokens_per_success_including_failures"])
        missing = self.run_stub("claude", [claude('["read","orders.ts"]'), TimeoutError()])
        self.assertEqual(missing["requests"][0]["total_tokens"], 20)
        self.assertIsNone(missing["total_tokens"])
        self.assertIsNone(bench.summarize([success, missing])["all_attempts"]["total_tokens"])

    @patch.object(Tools, "close", side_effect=TimeoutError)
    def test_cleanup_failure_keeps_usage(self, _close):
        row = self.run_stub("codex", [codex('["done",["orders.ts:2"]]')])
        self.assertEqual(row["cleanup_error"], "TimeoutError")
        self.assertEqual(row["total_tokens"], 15)

    def test_failed_verification_counts_reported_usage(self):
        row = self.run_stub("claude", [claude('["done",["theme.ts:2"]]')])
        self.assertEqual(row["status"], "wrong")
        self.assertEqual(row["total_tokens"], 20)
        self.assertEqual(row["cache_write_tokens"], 3)


if __name__ == "__main__":
    unittest.main()
