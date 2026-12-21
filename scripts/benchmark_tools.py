"""Small capability boundary for the benchmark's synthetic TypeScript project."""

import json
import os
import re
import select
import shutil
import signal
import subprocess
import time
from pathlib import Path

AST = ("definitions", "references", "callers", "impact")
LSP = ("find_symbol", "find_references", "go_to_definition")
ALL = ("rg", *LSP, *AST)
REGIMES = {
    "rg": ("rg",),
    "agent-lsp": LSP,
    "astlynx": AST,
    "free": ALL,
    "astlynx-first": ALL,
    "adaptive": ("route", *ALL),
}


class AgentLsp:
    """One local stdio MCP session per attempt, lazy on cold starts."""

    def __init__(self, root, env, entry="entry.ts", timeout=30):
        self.timeout = timeout
        if not shutil.which("typescript-language-server", path=env["PATH"]):
            raise RuntimeError("typescript-language-server missing from PATH")
        self.root, self.env = root, env
        self.serial = 0
        self.buffer = b""
        self.process = subprocess.Popen(
            ["agent-lsp", "typescript:typescript-language-server,--stdio"],
            cwd=root,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            self.rpc(
                "initialize",
                {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "benchmark", "version": "1"},
                },
            )
            self.rpc("notifications/initialized", {}, notify=True)
            self.call("start_lsp", root_dir=str(root), language_id="typescript")
            self.call("open_document", file_path=str(root / entry), language_id="typescript")
        except BaseException:
            self.close(startup_failed=True)
            raise

    def rpc(self, method, params, notify=False):
        self.serial += 1
        packet = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notify:
            packet["id"] = self.serial
        self.process.stdin.write(json.dumps(packet).encode() + b"\n")
        self.process.stdin.flush()
        if notify:
            return
        deadline = time.monotonic() + self.timeout
        while True:
            while b"\n" not in self.buffer:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([self.process.stdout], [], [], remaining)[0]:
                    raise TimeoutError("agent-lsp")
                chunk = os.read(self.process.stdout.fileno(), 65536)
                if not chunk:
                    raise RuntimeError("agent-lsp disconnected")
                self.buffer += chunk
            line, self.buffer = self.buffer.split(b"\n", 1)
            reply = json.loads(line)
            if reply.get("id") == self.serial:
                if "error" in reply:
                    raise RuntimeError("agent-lsp RPC failed")
                return reply["result"]

    def call(self, name, **arguments):
        reply = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if reply.get("isError"):
            raise RuntimeError(f"agent-lsp {name} failed")
        return "\n".join(part["text"] for part in reply["content"] if part["type"] == "text")

    def close(self, startup_failed=False):
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.process.wait()
        except ProcessLookupError:
            self.process.wait()
        finally:
            self.process.stdin.close()
            self.process.stdout.close()
            subprocess.run(
                ["agent-lsp", "daemon-stop", f"--root-dir={self.root}", "--language=typescript"],
                cwd=self.root,
                env=self.env,
                capture_output=True,
                timeout=10,
                check=not startup_failed,
            )


def identifier(name):
    if not isinstance(name, str) or not re.fullmatch(r"[a-zA-Z_]\w{0,63}", name, re.ASCII):
        raise ValueError("expected identifier")
    return name


def position(value):
    if type(value) is not int or not 1 <= value <= 10000:
        raise ValueError("invalid position")
    return value


class Tools:
    def __init__(self, root, sources, regime, task, name, context, binary):
        self.root, self.sources = root, sources
        self.regime, self.task, self.name = regime, task, name
        self.context, self.binary = context, binary
        self.env = {
            "AGENT_LSP_OUTPUT_FORMAT": "json",
            "PATH": os.environ["PATH"],
            "HOME": str(root.parent),
            "ASTLYNX_HOME": str(root.parent / "state"),
        }
        self.allowed = REGIMES[regime]
        self.first = {"adaptive": ("route",), "astlynx-first": AST}.get(regime)
        self.lsp = None
        self.used_ast = False
        self.rename_mode = "manual"
        self.preview_token = None

    def file(self, path):
        if path not in self.sources:
            raise ValueError("file outside fixture")
        return self.root / path

    def run(self, args, no_matches=False):
        proc = subprocess.run(
            args,
            check=False,
            env=self.env,
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=30,
        )
        if proc.returncode and not (no_matches and proc.returncode == 1):
            raise RuntimeError(f"{Path(args[0]).name} exit {proc.returncode}")
        return proc.stdout.replace(str(self.root) + "/", "")

    def ast(self, op, name):
        args = [self.binary, op, str(self.root), identifier(name)]
        self.used_ast = True
        if op == "route":
            args.extend(["--task", self.task])
        elif op != "definitions" and self.context != "plain":
            args.extend(["--context", self.context])
        return self.run([*args, "--json"])

    def semantic(self, op, *args):
        if self.lsp is None:
            self.lsp = AgentLsp(self.root, self.env)
        if op == "find_symbol":
            (name,) = args
            result = self.lsp.call(op, query=identifier(name))
        else:
            path, line, column = args
            result = self.lsp.call(
                op,
                file_path=str(self.file(path)),
                line=position(line),
                column=position(column),
                language_id="typescript",
            )
        return result.replace(str(self.root) + "/", "")

    def grep(self, name):
        return self.run(
            [
                "rg",
                "--no-config",
                "--sort",
                "path",
                "-nF",
                "--",
                identifier(name),
                *sorted(self.sources),
            ],
            no_matches=True,
        )

    def warm(self):
        if "rg" in self.allowed:
            self.grep(self.name)
        if "definitions" in self.allowed:
            self.ast("definitions", self.name)
        if "find_symbol" in self.allowed:
            self.semantic("find_symbol", self.name)

    def invoke(self, op, *args):
        if self.first and op not in self.first:
            raise ValueError("mandatory first search required")
        if op == "read":
            (path,) = args
            lines = self.file(path).read_text().splitlines()
            return "\n".join(f"{i}:{line}" for i, line in enumerate(lines, 1))
        if self.task == "rename" and self.rename_mode == "native":
            if op == "preview":
                self.preview_token = None
                if len(args) == 3:  # Older positional action.
                    path, line, column = args
                    self.file(path)
                    request = [path, str(position(line)), str(position(column)), "persistOrder"]
                else:
                    name, path = args
                    if name != self.name:
                        raise ValueError("wrong rename target")
                    self.file(path)
                    request = [name, "persistOrder", "--preview", "--from", path]
                self.used_ast = True
                plan = json.loads(
                    self.run([self.binary, "rename", str(self.root), *request, "--json"])
                )
                token = plan.pop("token", None) if isinstance(plan, dict) else None
                if not (
                    isinstance(token, str)
                    and re.fullmatch("[0-9a-f]{64}", token)
                    and plan.get("outcome") == "approval_required"
                    and isinstance(plan.get("result"), dict)
                    and plan["result"]
                ):
                    raise RuntimeError("native rename preview unavailable or incomplete")
                self.preview_token = token
                return json.dumps(plan, separators=(",", ":"))
            if op == "apply" and not args and self.preview_token:
                token, self.preview_token = self.preview_token, None
                return self.run([self.binary, "apply", str(self.root), token, "--json"])
            if op == "edit":
                raise ValueError("manual edits disabled")
        if op == "edit":
            if self.task != "rename":
                raise ValueError("read-only task")
            path, line, old, new = args
            file = self.file(path)
            lines = file.read_text().splitlines(keepends=True)
            index = position(line) - 1
            if index >= len(lines):
                raise ValueError("line outside file")
            lines[index], count = re.subn(rf"\b{identifier(old)}\b", identifier(new), lines[index])
            if count != 1:
                raise ValueError("expected exactly one match")
            file.write_text("".join(lines))
            if self.lsp:
                session, self.lsp = self.lsp, None
                session.close()
            return "edited"

        if op not in self.allowed:
            raise ValueError("navigation denied")
        if op in LSP:
            result = self.semantic(op, *args)
        elif op == "rg":
            result = self.grep(*args)
        elif op == "route":
            if args or not self.first:
                raise ValueError("route is only available as first search")
            result = self.ast(op, self.name)
        else:
            (name,) = args
            result = self.ast(op, name)
        self.first = None
        return result

    def close(self):
        try:
            if self.lsp:
                self.lsp.close()
        finally:
            if self.used_ast:
                self.run([self.binary, "stop"])
