"""Install a real npm package by name and a Cargo archive without publishing."""

import base64
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from urllib.parse import unquote
from threading import Thread

binary = Path(os.environ.get("BIN", "target/release/astlynx")).resolve()
name = "@example/astlynx-language-go"
version = "1.0.0"


class Registry(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/go.tgz":
            body = archive
            mime = "application/octet-stream"
        elif unquote(self.path) == "/" + name:
            body = json.dumps({
                "name": name,
                "dist-tags": {"latest": version},
                "versions": {version: {
                    "name": name, "version": version,
                    "dist": {
                        "tarball": url + "/go.tgz",
                        "integrity": "sha512-" + base64.b64encode(
                            hashlib.sha512(archive).digest()
                        ).decode(),
                    },
                }},
            }).encode()
            mime = "application/json"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def cli(*args):
    return json.loads(subprocess.check_output([binary, *args], env=env))


def check():
    assert cli("definitions", root, "Clock", "--json")["items"][0]["line"] == 2
    request = {
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "astlynx", "arguments": {
            "op": "effects", "name": "Clock", "root": str(root),
        }},
    }
    reply = subprocess.check_output(
        [binary, "mcp"], env=env, input=json.dumps(request) + "\n", text=True
    )
    result = json.loads(reply)["result"]
    assert json.loads(result["content"][0]["text"])["effects"][0]["kind"] == "time"
    cli("language", "remove", "go")
    assert cli("index", root, "--json")["files"] == 0


with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(
    ("127.0.0.1", 0), Registry
) as server:
    tmp = Path(tmp).resolve()
    root = tmp / "project"
    root.mkdir()
    (root / "clock.go").write_text("package app\nfunc Clock() { time.Now() }")
    url = f"http://127.0.0.1:{server.server_port}"
    env = dict(os.environ, ASTLYNX_HOME=str(tmp / "state"),
               npm_config_update_notifier="false", npm_config_registry=url, npm_config_cache=str(tmp / "cache"),
               npm_config_userconfig=os.devnull, npm_config_fetch_retries="0")
    package = tmp / "go"
    shutil.copytree("examples/go", package)
    subprocess.run(["npm", "pack", "--ignore-scripts", "--silent"],
                   env=env, cwd=package, check=True)
    tarball = next(package.glob("*.tgz"))
    archive = tarball.read_bytes()
    tarball.unlink()
    env["npm_config_cache"] = str(tmp / "client-cache")
    Thread(target=server.serve_forever, daemon=True).start()
    try:
        assert cli("index", root, "--json")["files"] == 0
        digest = cli("install", f"npm:{name}@{version}")["digest"]
        check()
        print("npm by scoped name and version, CLI and MCP OK")
        (package / "Cargo.toml").write_text(
            '[package]\nname="astlynx-language-go"\nversion="1.0.0"\n'
            'edition="2021"\nlicense="MIT"\ndescription="Test language"\nrepository="https://github.com/qisoft/astlynx"\n'
            'publish=false\n[workspace]\n'
        )
        (package / "src").mkdir()
        (package / "src/lib.rs").write_text("//! Data package for Astlynx.\n")
        subprocess.run(["cargo", "package", "--offline", "--no-verify",
                        "--target-dir", tmp / "target"], cwd=package, check=True)
        crate = next((tmp / "target/package").glob("*.crate"))
        assert cli("install", crate)["digest"] == digest
        check()
        print("Cargo archive, matching digest, CLI and MCP OK")
    finally:
        server.shutdown()
        cli("stop")
