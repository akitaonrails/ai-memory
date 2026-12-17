import io
import json
from contextlib import redirect_stdout, redirect_stderr
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

import benchmark as bench


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get("Authorization")))
        if self.server.redirect:
            self.send_response(302)
            self.send_header("Location", "/should-not-be-requested")
            self.end_headers()
            return
        wire = json.dumps(self.server.hits).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(wire)))
        self.end_headers()
        self.wfile.write(wire)

    def log_message(self, *args):
        pass


class BenchmarkTest(unittest.TestCase):
    case = {"id": "vi", "workspace": "bench", "project": "target",
            "query": "sự cố hàng đợi", "relevant": ["events/a.md", "events/b.md"]}

    def setUp(self):
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(worker.join)
        self.addCleanup(self.server.shutdown)
        self.server.requests = []
        self.server.redirect = False
        self.server.hits = [self.hit("other.md"), self.hit("events/a.md"), self.hit("events/a.md")]
        self.api = f"http://127.0.0.1:{self.server.server_port}/api/v1"
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.fixture = Path(temp.name) / "cases.json"
        self.fixture.write_text(json.dumps([self.case]), encoding="utf-8")

    @staticmethod
    def hit(path, project="target"):
        return {"workspace": "bench", "project": project, "path": path, "snippet": "private content"}

    def cli(self):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err), patch.dict(
            bench.os.environ, {"AI_MEMORY_BENCH_TOKEN": "test-token"}
        ):
            status = bench.main(["--fixture", str(self.fixture), "--api-base", self.api, "--repeats", "2"])
        return status, out.getvalue(), err.getvalue()

    def test_end_to_end_report_and_scope(self):
        status, out, err = self.cli()
        self.assertEqual((status, err), (0, ""))
        result = json.loads(out)
        self.assertEqual(result["mean_recall_at_5"], 0.5)
        self.assertEqual(result["mean_recall_at_10"], 0.5)
        self.assertEqual(result["mrr_at_10"], 0.5)
        self.assertEqual(result["first_request_duplicate_hits"], 1)
        self.assertEqual(len(self.server.requests), 3)
        for url, auth in self.server.requests:
            parsed = urlsplit(url)
            self.assertEqual(parsed.path, "/api/v1/search")
            self.assertEqual(auth, "Bearer test-token")
            self.assertEqual(parse_qs(parsed.query), {
                "workspace": ["bench"], "project": ["target"],
                "q": ["sự cố hàng đợi"], "limit": ["10"],
            })
        self.assertNotIn("private content", out)
        self.assertNotIn("test-token", out)

    def test_out_of_scope_hit_fails_closed(self):
        self.server.hits = [self.hit("events/a.md", "sibling")]
        status, out, err = self.cli()
        self.assertEqual((status, out), (1, ""))
        self.assertIn("out-of-scope", err)
        self.assertEqual(len(self.server.requests), 1)

    def test_redirects_not_followed(self):
        self.server.redirect = True
        status, out, err = self.cli()
        self.assertEqual((status, out), (1, ""))
        self.assertIn("HTTP 302", err)
        self.assertEqual(len(self.server.requests), 1)

    def test_bad_fixture_never_requests(self):
        self.fixture.write_text(json.dumps([self.case, self.case]), encoding="utf-8")
        status, out, err = self.cli()
        self.assertEqual((status, out), (1, ""))
        self.assertIn("unique", err)
        self.assertFalse(self.server.requests)

    def test_negative_queries_are_separate_and_count_every_attempt(self):
        negative = {k: v for k, v in self.case.items() if k != "relevant"}
        negative.update(id="negative", expected_empty=True)
        unsafe_hit = self.hit("irrelevant.md")
        results = iter([([self.hit("events/a.md")], 1.0)] * 3 + [([], 1.0), ([unsafe_hit], 1.0), ([], 1.0)])
        report = bench.benchmark([self.case, negative], lambda _: next(results), 2)
        self.assertEqual(report["positive_cases"], 1)
        self.assertEqual(report["mean_recall_at_5"], 0.5)
        self.assertEqual(report["negative_cases"], 1)
        self.assertEqual(report["negative_requests"], 3)
        self.assertEqual(report["negative_false_positive_requests"], 1)
        self.assertEqual(report["negative_false_positive_rate"], 1 / 3)
        self.fixture.write_text(json.dumps([negative]), encoding="utf-8")
        status, out, err = self.cli()
        self.assertEqual((status, err), (0, ""))
        report = json.loads(out)
        self.assertIsNone(report["mean_recall_at_5"])
        self.assertEqual(report["negative_false_positive_rate"], 1)

    def test_negative_case_cannot_also_name_relevant_paths(self):
        self.fixture.write_text(json.dumps([{**self.case, "expected_empty": True}]), encoding="utf-8")
        status, out, err = self.cli()
        self.assertEqual((status, out), (1, ""))
        self.assertIn("cannot name relevant paths", err)
        self.assertFalse(self.server.requests)

    def test_percentiles(self):
        self.assertEqual(bench.percentiles([3, 1, 2]), {"p50_ms": 2, "p95_ms": 3, "p99_ms": 3})
        self.assertEqual(bench.percentiles(range(1, 101)), {"p50_ms": 50, "p95_ms": 95, "p99_ms": 99})

    def test_rejects_non_loopback_plain_http_and_embedded_credentials(self):
        for url in ("http://example.com/api/v1", "https://user:pass@example.com/api/v1",
                    "https://example.com/api/v1#fragment"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                bench.endpoint(url)


if __name__ == "__main__":
    unittest.main()
