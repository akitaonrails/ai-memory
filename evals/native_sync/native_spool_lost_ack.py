#!/usr/bin/env python3
"""Opt-in loopback smoke: native hook spools, lost commit ACK, exact retry."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import runpy
import secrets
from tempfile import TemporaryDirectory


def helpers():
    script = Path(__file__).resolve().parents[2] / "scripts/check-native-replay-restart.py"
    return runpy.run_path(str(script))


def relay_handler(state, token, fixture):
    request, require, observations, outcome = (
        fixture[name] for name in ("request", "require", "observations", "outcome")
    )

    class Relay(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, response):
            status, body = response
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path != "/healthz":
                self.send_error(404)
                return
            self.reply(request(state["port"], "/healthz", token))

        def do_POST(self):
            if self.path != "/hook/batch":
                self.send_error(404)
                return
            if self.headers.get("Authorization") != f"Bearer {token}":
                self.send_error(401)
                return
            size = int(self.headers.get("Content-Length", "0"))
            if not 1 <= size <= 65536:
                self.send_error(400)
                return
            body = self.rfile.read(size)
            if state["withhold"]:
                # The client transport may automatically retry. Do not forward
                # another attempt before the controlled server restart.
                self.close_connection = True
                if state["first"] is None:
                    state["first"] = body
                    response = request(state["port"], "/hook/batch", token, body)
                    outcome(response, "stored")
                    rows = observations(state["root"])
                    require(
                        len(rows) == 1 and "prompt-client-a" in rows[0][1],
                        "did not observe one persisted A before dropping acknowledgment",
                    )
                    state["before_drop"] = rows
                return

            response = request(state["port"], "/hook/batch", token, body)
            state["retries"].append((body, response))
            self.reply(response)

    return Relay


@contextmanager
def listening(relay):
    relay.server_activate()
    with ThreadPoolExecutor(1) as worker:
        task = worker.submit(relay.serve_forever, poll_interval=0.05)
        try:
            yield
        finally:
            relay.shutdown()
            task.result(timeout=10)


def stage(binary, client, port, token, fixture):
    project = client / "fixture"
    project.mkdir(parents=True)
    (project / ".ai-memory.toml").write_text(
        'project = "fixture"\nworkspace = "replay-smoke"\n', encoding="utf-8"
    )
    fixture["native_client"](
        binary, client, port, token,
        ["hook", "--auth-token", token, "--event", "user-prompt-submit", "--agent", "claude-code"],
        json.dumps({"session_id": client.name, "cwd": str(project),
                    "prompt": f"prompt-{client.name}"}),
    )


def entry_identity(files, require):
    require(len(files) == 1, "expected one on-disk native spool entry")
    # The spool may change its retry counters after a failed delivery.
    entry = json.loads(next(iter(files.values())))
    return entry["url"], json.loads(entry["body"])


def smoke(binary, root):
    fixture = helpers()
    host, require, server, observations, native_client, pending, outcome = (
        fixture[name] for name in
        ("HOST", "require", "server", "observations", "native_client", "pending", "outcome")
    )
    token = secrets.token_hex(32)
    a, b = root / "client-a", root / "client-b"
    state = {"root": root, "withhold": True, "first": None, "retries": []}
    handler = relay_handler(state, token, fixture)
    with HTTPServer((host, 0), handler, bind_and_activate=False) as relay:
        relay.server_bind()
        port = relay.server_port
        for client in (a, b):
            stage(binary, client, port, token, fixture)

        def recover(client, *, expected_returncode=0):
            return json.loads(native_client(
                binary, client, port, token, ["recover", "--json"],
                expected_returncode=expected_returncode,
            ))

        a_identity = entry_identity(pending(a), require)
        b_original = pending(b)
        entry_identity(b_original, require)
        with listening(relay):
            with server(binary, root, token) as upstream_port:
                state["port"] = upstream_port
                require(not observations(root), "offline staging changed the server")
                report = recover(a, expected_returncode=1)
                require(state.get("before_drop"), "relay never withheld an observed committed write")
                require(report["reachable"] is True and report["spool_incomplete"] is True
                        and report["spool"] == {
                    "sent": 0, "remaining": 1, "dropped": 0,
                }, f"native recover did not retain unacknowledged work: {report!r}")
                require(entry_identity(pending(a), require) == a_identity
                        and pending(b) == b_original, "pending event identity changed")

            with server(binary, root, token, upstream_port), ThreadPoolExecutor(2) as clients:
                require(observations(root) == state["before_drop"],
                        "first committed observation did not survive restart")
                state["withhold"] = False
                reports = list(clients.map(recover, (a, b)))
                for client, report in zip((a, b), reports):
                    require(report["reachable"] is True and report["spool"] == {
                        "sent": 1, "remaining": 0, "dropped": 0,
                    }, f"native recover did not acknowledge the item: {report!r}")
                    require(not pending(client), "acknowledged native item remains pending")

                require(len(state["retries"]) == 2, "expected one accepted request per outbox")
                seen = set()
                for body, response in state["retries"]:
                    label = "replayed" if body == state["first"] else "stored"
                    # The only other request must carry B's originally spooled event.
                    if label == "stored":
                        b_url, b_body = entry_identity(b_original, require)
                        require(json.loads(body) == [{"url": b_url, "body": b_body}],
                                "independent B request differs from staged event")
                    outcome(response, label)
                    seen.add(label)
                require(seen == {"replayed", "stored"}, "did not see both normal outcomes")
                first = state["before_drop"][0]
                rows = observations(root)
                other = [row for row in rows if row != first]
                require(len(rows) == 2 and first in rows and len(other) == 1
                        and "prompt-client-b" in other[0][1]
                        and all(row[2:] == ("replay-smoke", "fixture") for row in rows),
                        f"unexpected durable observations: {rows!r}")
                repeats = list(clients.map(recover, (a, b)))
                require(all(r["reachable"] is True and r["spool"] == {
                    "sent": 0, "remaining": 0, "dropped": 0,
                } for r in repeats) and len(state["retries"]) == 2
                        and observations(root) == rows, "repeat recover was not a no-op")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="built native ai-memory executable")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with TemporaryDirectory(prefix="amh-native-spool-lost-ack-") as root:
        smoke(binary, Path(root))
    print("PASS: native pending item survived post-commit lost ACK; exact retry replayed")


if __name__ == "__main__":
    main()
