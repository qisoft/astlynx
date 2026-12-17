"""Offline regression tests. No credentials, models or unreleased binaries."""

import contextlib
import io
import json
import os
import unittest
from unittest.mock import patch

import agent_benchmark as bench
import benchmark_providers as api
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
                        self.assertEqual(row["reads"], 1)
                        self.assertEqual(row["tool_calls"], len(row["calls"]))
                        self.assertIsNone(row["total_tokens"])
        request.assert_not_called()
        semantic.assert_any_call("find_symbol", "save")
        run.assert_called()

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

    def run_stub(self, provider, responses):
        args = bench.parse([])
        args.provider = provider
        with patch.object(api, "request", side_effect=responses) as send:
            row = bench.attempt(args, "rg", "locate", "unique", "cold", "plain", 1)
            if len(responses) > 1:
                messages = send.call_args.args[2]
                self.assertIn("export function archiveOrder", messages[2]["content"])
            return row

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
