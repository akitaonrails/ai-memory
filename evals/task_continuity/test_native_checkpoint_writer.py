"""Response contract checks plus an opt-in native writer role smoke."""
import os
from pathlib import Path
import unittest

from native_checkpoint_writer import WRITER, smoke, verify_history, verify_refusal


def history_fixture():
    return {"total": 2, "versions": [
        {"id": "new", "is_latest": True, "supersedes": "old", "author": {"username": WRITER}},
        {"id": "old", "is_latest": False},
    ]}


class WriterContract(unittest.TestCase):
    def test_matches_the_read_only_denial(self):
        verify_refusal({"error": {"code": -32603,
                                 "message": "you have read access and this needs write."}})

    def test_does_not_count_success_or_unrelated_errors_as_denials(self):
        for reply in (
            {"result": {}},
            {"error": {"code": -32600, "message": "precondition_failed"}},
            {"error": {"code": -32603, "message": "storage unavailable"}},
        ):
            with self.subTest(reply=reply), self.assertRaisesRegex(ValueError, "permission denial"):
                verify_refusal(reply)

    def test_history_requires_the_correct_author_and_predecessor(self):
        verify_history(history_fixture(), previous="old", current="new")
        for patch in ({"author": {"username": "not-the-writer"}},
                      {"supersedes": "wrong"}, {"is_latest": False}):
            snapshot = history_fixture()
            snapshot["versions"][0].update(patch)
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                verify_history(snapshot, previous="old", current="new")

    def test_does_not_ignore_extra_revisions(self):
        snapshot = history_fixture()
        snapshot["total"] = 3
        snapshot["versions"].append({"id": "unexpected", "is_latest": False})
        with self.assertRaisesRegex(ValueError, "exactly one accepted revision"):
            verify_history(snapshot, previous="old", current="new")


@unittest.skipUnless(os.environ.get("AI_MEMORY_NATIVE_RESTART_BINARY"),
                     "set trusted local binary to run the loopback contract")
class NativeWriter(unittest.TestCase):
    def test_restricted_grants_and_attribution_after_restart(self):
        binary = Path(os.environ["AI_MEMORY_NATIVE_RESTART_BINARY"]).resolve(strict=True)
        result = smoke(binary)
        self.assertEqual(result["principals"], 2)
        self.assertEqual(result["authorized_versions"], 1)
        self.assertEqual(result["permission_denials"], 2)
        self.assertTrue(result["cold_checkpoint_matches"])
        self.assertTrue(result["stored_author_matches"])
        self.assertTrue(result["sibling_unchanged"])
        self.assertFalse(result["task_test_publisher_attested"])
