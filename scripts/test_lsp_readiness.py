"""Exercise the actual CLI and MCP with a deterministic stdio language server."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


def serve():
    stream = sys.stdin.buffer
    opened = []
    attempts = 0
    while header := stream.readline():
        size = int(header.split(b":")[1])
        assert stream.readline() == b"\r\n"
        msg = json.loads(stream.read(size))
        method = msg["method"]
        if method == "textDocument/didOpen":
            opened.append(msg["params"]["textDocument"]["uri"])
        if "id" not in msg:
            continue
        reply = {"jsonrpc": "2.0", "id": msg["id"]}
        if method == "initialize":
            reply["result"] = {"capabilities": {"referencesProvider": True}}
        else:
            assert method == "textDocument/references"
            params = msg["params"]
            assert params["context"]["includeDeclaration"] is True
            assert params["position"] == {"line": 0, "character": 4}
            assert opened == [params["textDocument"]["uri"]]
            attempts += 1
            scenario = Path(opened[0]).stem

            def location(uri, line):
                return {
                    "uri": uri,
                    "range": {
                        "start": {"line": line, "character": 4},
                        "end": {"line": line, "character": 8},
                    },
                }

            rows = [location(opened[0], 0)]
            if scenario == "alternate" and attempts == 1:
                rows[0]["uri"] = opened[0].replace("file:///", "file:/")
                rows *= 2
            elif scenario == "empty":
                rows = []
            elif scenario == "cross" or (scenario in ("recover", "alternate") and attempts == 2):
                rows.append(location(Path("consumer.py").resolve().as_uri(), 1))
            elif scenario == "failure" and attempts == 2:
                return
            reply["result"] = rows
        body = json.dumps(reply).encode()
        sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        sys.stdout.buffer.flush()


class References(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name).resolve()
        self.root = home / "repo"
        self.root.mkdir()
        provider = {
            "language": "python",
            "command": sys.executable,
            "args": [str(Path(__file__).resolve()), "--server"],
        }
        (home / "providers.json").write_text(json.dumps([provider]))
        self.env = dict(os.environ, ASTLYNX_HOME=str(home))
        self.addCleanup(self.cli, "stop")

    def cli(self, *args, payload=None):
        binary = os.environ.get("BIN", "target/debug/astlynx")
        return subprocess.check_output(
            [binary, *args], env=self.env, text=True, input=payload, timeout=15
        )

    def query(self, scenario, mcp=False, provider=sys.executable):
        file = scenario + ".py"
        (self.root / file).write_text("def leaf(): return 7\n")
        (self.root / "consumer.py").write_text(
            f"from {scenario} import *\nx = leaf()\n"
        )
        if mcp:
            args = {
                "op": "lsp",
                "root": str(self.root),
                "file": file,
                "line": 1,
                "column": 5,
                "method": "references",
                "provider": provider,
            }
            call = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "astlynx", "arguments": args},
            }
            result = json.loads(self.cli("mcp", payload=json.dumps(call) + "\n"))[
                "result"
            ]
            self.assertFalse(result["isError"])
            reply = json.loads(result["content"][0]["text"])
        else:
            reply = json.loads(
                self.cli(
                    "lsp",
                    self.root,
                    file,
                    "1",
                    "5",
                    "references",
                    "--provider",
                    provider,
                    "--json",
                )
            )
        self.assertEqual(reply["completeness"], "unknown")
        return reply

    def test_cli_declaration_only_recovers(self):
        reply = self.query("recover")
        self.assertEqual(reply["reference_attempts"], 2)
        self.assertEqual(reply["reference_scope"], "cross_file")
        self.assertEqual(len(reply["result"]), 2)

    def test_alternate_uri_and_duplicate_declarations(self):
        reply = self.query("alternate", mcp=True)
        self.assertEqual(reply["reference_attempts"], 2)
        self.assertEqual(reply["reference_scope"], "cross_file")

    def test_mcp_cross_file_still_uncertain(self):
        reply = self.query("cross", mcp=True)
        self.assertEqual(reply["reference_attempts"], 1)
        self.assertEqual(reply["reference_scope"], "cross_file")

    def test_mcp_probe_bounded_and_preserves_partial(self):
        for scenario in ("local", "failure"):
            reply = self.query(scenario, mcp=True)
            self.assertEqual(reply["reference_attempts"], 2)
            self.assertEqual(reply["reference_scope"], "document_only")
            self.assertEqual(len(reply["result"]), 1)

    def test_empty_still_retried(self):
        reply = self.query("empty")
        self.assertEqual(reply["reference_attempts"], 3)
        self.assertEqual(reply["reference_scope"], "empty")
        self.assertEqual(reply["result"], [])

    def test_missing_provider(self):
        self.assertIn("unavailable", self.query("missing", provider="no-such-provider"))


if __name__ == "__main__":
    if sys.argv[1:] == ["--server"]:
        serve()
    else:
        unittest.main()
