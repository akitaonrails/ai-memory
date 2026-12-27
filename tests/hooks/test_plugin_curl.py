"""Exercise the generated launcher with real curl and a loopback-only server."""

import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

LAUNCHER = Path(__file__).resolve().parents[2] / "plugins/claude-code/scripts/ai-memory-hook"


class Receiver(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.requests.append((self.path, self.headers, body))
        if self.path.startswith("/slow/"):
            self.server.release.wait(3)
            return
        self.send_response(202)
        self.end_headers()
        self.wfile.write(b"queued")

    def log_message(self, *args):
        pass


class PluginCurl(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.repo = self.home / "checkout" / "work dir"
        self.repo.mkdir(parents=True)
        for tool in ("cat", "curl"):
            (self.home / tool).symlink_to(shutil.which(tool))
        self.server = HTTPServer(("127.0.0.1", 0), Receiver)
        self.server.requests = []
        self.server.release = threading.Event()
        threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.addCleanup(self.server.release.set)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.env = dict(
            HOME=str(self.home), PATH=str(self.home), CLAUDE_PLUGIN_ROOT=str(LAUNCHER.parents[1]),
            # Also bypass fixed system install paths on developer machines.
            CLAUDE_PLUGIN_OPTION_AI_MEMORY_BIN=str(self.home / "missing"),
            AI_MEMORY_HOOK_CURL_FALLBACK="1", AI_MEMORY_SERVER_URL=self.url + "/base/",
            AI_MEMORY_AUTH_TOKEN="test-only",
        )
        self.body = json.dumps(dict(cwd=str(self.repo), session_id="session",
                                    prompt="quoted \"text\"\n", hook_event_name="UserPromptSubmit")).encode()

    def launch(self, **changes):
        result = subprocess.run(
            ["/bin/sh", LAUNCHER, "claude-code", "user-prompt-submit"],
            cwd=self.repo, input=self.body, capture_output=True, timeout=5,
            env={**self.env, **changes}, check=True,
        )
        self.assertEqual(result.stderr, b"")
        self.assertEqual(json.loads(result.stdout), {})

    def test_requires_explicit_consent_and_unmarked_checkout(self):
        for key in ("AI_MEMORY_HOOK_CURL_FALLBACK", "AI_MEMORY_SERVER_URL", "AI_MEMORY_AUTH_TOKEN"):
            self.launch(**{key: ""})
        self.launch(AI_MEMORY_AUTH_TOKEN="invalid\r\nX-Other: value")
        self.launch(AI_MEMORY_SERVER_URL=self.url + "@127.0.0.1:" + str(self.server.server_port))
        for directory in (self.home, self.repo.parent, self.repo):
            marker = directory / ".ai-memory.toml"
            marker.write_text('[capture]\nignore_paths = ["private/**"]\n')
            self.launch()
            marker.unlink()
        self.assertEqual(self.server.requests, [])

    def test_native_binary_takes_precedence(self):
        binary = self.home / "ai-memory"
        binary.write_text("#!/bin/sh\ncat >/dev/null\n: >ran\necho '{}'\n")
        binary.chmod(0o755)
        self.launch(CLAUDE_PLUGIN_OPTION_AI_MEMORY_BIN="")
        self.assertTrue((self.repo / "ran").exists())
        self.assertEqual(self.server.requests, [])

    def test_authenticated_post(self):
        curl = self.home / "curl"
        real = curl.resolve()
        curl.unlink()
        curl.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" >args\nexec "{real}" "$@"\n')
        curl.chmod(0o755)
        (self.home / ".curlrc").write_text("verbose\nurl = " + self.url + "/extra\n")
        self.launch()
        self.assertNotIn("test-only", (self.repo / "args").read_text())
        [(path, headers, body)] = self.server.requests
        self.assertEqual(path, "/base/hook?event=user-prompt-submit&agent=claude-code")
        self.assertEqual(headers["Authorization"], "Bearer test-only")
        self.assertEqual(headers["Content-Type"], "application/json")
        self.assertEqual(headers["X-AI-Memory-Client"], "hook-sh")
        self.assertEqual(body, self.body)

    def test_slow_server(self):
        start = time.monotonic()
        self.launch(AI_MEMORY_SERVER_URL=self.url + "/slow")
        self.assertLess(time.monotonic() - start, 2.5)
        self.assertEqual(len(self.server.requests), 1)


if __name__ == "__main__":
    unittest.main()
