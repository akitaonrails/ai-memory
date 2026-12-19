"""Harness controls only; the separate smoke requires a real native binary."""

from http.client import HTTPConnection, RemoteDisconnected
from http.server import HTTPServer
import json
import unittest

from native_spool_lost_ack import entry_identity, listening, relay_handler


class RelayControls(unittest.TestCase):
    def test_delivery_barrier_withholds_only_in_failure_phase(self):
        token = "test-fixture-token"
        fixture_body = b'[{"url":"fixture","body":{"prompt":"a"}}]'
        upstream_calls = []
        row = ("fixture-id", "prompt-client-a")

        def request(port, path, bearer, body=None):
            if path == "/healthz":
                return 200, b"{}"
            self.assertEqual((port, path, bearer, body),
                             (12345, "/hook/batch", token, fixture_body))
            upstream_calls.append(body)
            response = b"stored" if len(upstream_calls) == 1 else b"replayed"
            return 200, response

        def assert_stored(response, expected):
            self.assertEqual((response, expected), ((200, b"stored"), "stored"))

        def read_observations(root):
            self.assertEqual(root, "disposable-fixture")
            self.assertEqual(upstream_calls, [fixture_body])
            return [row]

        def exchange(method, path, body=None):
            client = HTTPConnection("127.0.0.1", relay.server_port, timeout=2)
            try:
                client.request(method, path, body, {"Authorization": f"Bearer {token}"})
                with client.getresponse() as response:
                    return response.status, response.read()
            finally:
                client.close()

        state = {"port": 12345, "root": "disposable-fixture", "withhold": True,
                 "first": None, "retries": []}
        fixture = {"request": request, "require": self.assertTrue, "outcome": assert_stored,
                   "observations": read_observations}
        with HTTPServer(("127.0.0.1", 0), relay_handler(state, token, fixture),
                        bind_and_activate=False) as relay:
            relay.server_bind()
            with listening(relay):
                self.assertEqual(exchange("GET", "/healthz"), (200, b"{}"))
                with self.assertRaises(RemoteDisconnected):
                    exchange("POST", "/hook/batch", fixture_body)
                with self.assertRaises(RemoteDisconnected):
                    exchange("POST", "/hook/batch", fixture_body)
                self.assertEqual(upstream_calls, [fixture_body])
                self.assertEqual(state["before_drop"], [row])
                state["withhold"] = False
                self.assertEqual(exchange("POST", "/hook/batch", fixture_body), (200, b"replayed"))
        self.assertEqual(upstream_calls, [fixture_body, fixture_body])
        self.assertEqual(state["retries"], [(fixture_body, (200, b"replayed"))])

    def test_spool_retry_count_does_not_change_logical_identity(self):
        entry = {"url": "fixture", "body": '{"prompt":"a"}', "attempts": 0}
        first = entry_identity({"event.json": json.dumps(entry)}, self.assertTrue)
        entry["attempts"] = 1
        self.assertEqual(first, entry_identity({"event.json": json.dumps(entry)}, self.assertTrue))
        with self.assertRaises(AssertionError):
            entry_identity({}, self.assertTrue)


if __name__ == "__main__":
    unittest.main()
