"""Contract checks for the Atlas adapter; native execution is opt-in."""
import io
import json
from email.message import Message
import os
from pathlib import Path
import unittest

from native_checkpoint_cas import PATH, read_message, smoke, verify_cas


def envelope(result):
    return {"result": {"content": [{"text": json.dumps(result)}]}}


def pair():
    return [
        {"client": "a", "observed_id": "old",
         "reply": envelope({"path": PATH, "page_id": "winner"})},
        {"client": "b", "observed_id": "old",
         "reply": {"error": {"code": -32600, "data": {"reason": "precondition_failed",
                   "path": PATH, "expected_page_id": "old", "current_page_id": "winner"}}}},
    ]


class FixtureContract(unittest.TestCase):
    def test_accepts_only_a_matching_winner_and_stale_response(self):
        self.assertEqual(verify_cas("old", pair()), ("a", "winner"))

    def test_rejects_two_successes(self):
        contenders = pair()
        contenders[1]["reply"] = envelope({"path": PATH, "page_id": "other"})
        with self.assertRaisesRegex(ValueError, "one winner"):
            verify_cas("old", contenders)

    def test_rejects_unrelated_error(self):
        contenders = pair()
        contenders[1]["reply"]["error"]["data"]["current_page_id"] = "other"
        with self.assertRaisesRegex(ValueError, "documented stale-version error"):
            verify_cas("old", contenders)

    def test_sse_ignores_unrelated_frames(self):
        input_file = io.BytesIO(b": hello\r\n\r\ndata: {\"id\": 6}\r\n\r\n"
                                b"event: message\n"
                                b"data: {\"id\": 7,\n"
                                b"data: \"result\": {}}\n\n")
        input_file.headers = Message()
        input_file.headers["Content-Type"] = "text/event-stream"
        self.assertEqual(read_message(input_file, 7), {"id": 7, "result": {}})


@unittest.skipUnless(os.environ.get("AI_MEMORY_NATIVE_RESTART_BINARY"),
                     "set trusted stock binary to run the loopback contract")
class NativeCheckpointCas(unittest.TestCase):
    def test_same_version_cas_survives_restart(self):
        binary = Path(os.environ["AI_MEMORY_NATIVE_RESTART_BINARY"]).resolve(strict=True)
        outcome = smoke(binary)
        self.assertTrue(outcome["cold_version_matches"])
        self.assertTrue(outcome["sibling_unchanged"])


if __name__ == "__main__":
    unittest.main()
