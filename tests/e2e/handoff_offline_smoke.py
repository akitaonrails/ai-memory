#!/usr/bin/env python3
"""Test private MCP handoff transfer against a local, prebuilt ai-memory CLI."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
from threading import Barrier
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


PROTOCOL = "2026-07-28"
SCOPE = {"workspace": "default", "project": "handoff-smoke"}
SUMMARY = "Offline fixture: continue the synthetic handoff."
PREFIX = "memory_handoff_"


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def require(condition, message):
    if not condition:
        raise ValueError(message)


def mcp(base, token, name, args):
    payload = {
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {
            "name": name, "arguments": args,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "handoff-smoke", "version": "1"},
            },
        },
    }
    request = Request(base + "/mcp", data=json.dumps(payload).encode(), headers={
        "Authorization": "Bearer " + token,
        "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": PROTOCOL, "MCP-Method": "tools/call", "MCP-Name": name,
    })
    with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=10) as response:
        envelope = json.load(response)
    result = envelope.get("result") or {}
    if "error" in envelope or result.get("isError"):
        raise ValueError(f"{name}: tool error: {envelope.get('error') or result.get('content')}")
    return result.get("structuredContent") or json.loads(result["content"][0]["text"])


def smoke(binary):
    with tempfile.TemporaryDirectory(prefix="ai-memory-handoff-smoke-") as temp:
        root = Path(temp)
        data = root / "memory"
        home = root / "home"
        home.mkdir()
        # Explicit allowlist: never inherit provider credentials, user configs or proxies.
        env = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "WINDIR")
               if key in os.environ}
        token = secrets.token_urlsafe()
        env.update(
            HOME=str(home), USERPROFILE=str(home), APPDATA=str(home), LOCALAPPDATA=str(home),
            XDG_CONFIG_HOME=str(home), XDG_DATA_HOME=str(home), XDG_CACHE_HOME=str(home),
            XDG_STATE_HOME=str(home), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
            AI_MEMORY_DATA_DIR=str(data), AI_MEMORY_AUTH_TOKEN=token,
            AI_MEMORY_EMBEDDING_PROVIDER="none",
        )
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{listener.getsockname()[1]}"
        base = "http://" + address
        env["AI_MEMORY_SERVER_URL"] = base

        def cli(*args):
            result = subprocess.run([str(binary), *args], env=env, cwd=root,
                                    capture_output=True, check=True, timeout=20)
            return json.loads(result.stdout)

        data.mkdir()
        (data / "config.toml").write_text(
            "[auth]\n" + f'token_pepper = "{secrets.token_hex(32)}"\n', encoding="utf-8",
        )
        with subprocess.Popen(
            [str(binary), "serve", "--transport", "http", "--bind", address, "--enable-api",
             "--workspace", SCOPE["workspace"], "--project", SCOPE["project"]],
            env=env, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        ) as server:
            try:
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline and server.poll() is None:
                    try:
                        mcp(base, token, "memory_status", {})
                        break
                    except URLError as exc:
                        if isinstance(exc, HTTPError):
                            raise
                        time.sleep(0.1)
                else:
                    raise ValueError("local MCP server failed to start")
                keys = []
                for name in ("fixture-owner", "fixture-peer"):
                    cli("user", "add-human", "--username", name, "--json")
                    keys.append(cli("api-key", "add", "--username", name, "--label", "smoke",
                                    "--json")["token"])
                owner, peer = keys
                handoff = mcp(base, owner, PREFIX + "begin",
                              {**SCOPE, "summary": SUMMARY})["handoff_id"]
                arguments = {**SCOPE, "handoff_id": handoff}
                blocked = mcp(base, peer, PREFIX + "accept", arguments)
                require(blocked.get("status") == "none_pending" and blocked.get("handoff") is None,
                        "another authenticated user could read or consume a private handoff")
                gate = Barrier(2, timeout=5)

                def claim():
                    gate.wait()
                    return mcp(base, owner, PREFIX + "accept", arguments)

                with ThreadPoolExecutor(max_workers=2) as pool:
                    futures = [pool.submit(claim) for _ in range(2)]
                    claims = [future.result() for future in futures]
                require(sorted(row["status"] for row in claims) == ["claimed", "none_pending"],
                        "exactly one simultaneous owner request must claim the handoff")
                won = next(row for row in claims if row["status"] == "claimed")
                require(SUMMARY in json.dumps(won["handoff"]), "claimed handoff lost fixture text")
                replay = mcp(base, owner, PREFIX + "accept", arguments)
                require(replay.get("status") == "none_pending" and replay.get("handoff") is None,
                        "retry unexpectedly returned an already-consumed handoff")
            finally:
                if server.poll() is None:
                    server.terminate()
                    try:
                        server.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        server.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    args = parser.parse_args()
    try:
        smoke(args.binary.resolve(strict=True))
    except subprocess.CalledProcessError as exc:
        sys.exit(f"handoff smoke failed: native CLI {exc.cmd[1:3]} (exit {exc.returncode}): "
                 + exc.stderr.decode(errors="replace").strip())
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired) as exc:
        sys.exit(f"handoff smoke failed: {exc}")
    print("PASS: private handoff stayed with its owner; exactly one concurrent claim; retry empty")


if __name__ == "__main__":
    main()
