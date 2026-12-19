import os
from pathlib import Path
import unittest

from native_task_selection import compare, smoke


class Selection(unittest.TestCase):
    def test_ambiguous_matching_timestamp_withholds(self):
        def page(path, status):
            return dict(path=path, updated_at="2026-01-01T00:00:00Z",
                        body_markdown=f"task: a\nbuild: one\nstatus: {status}\nnext: check")
        arms = compare([page("notes/a.md", "failed"), page("notes/b.md", "passed")],
                       None, "a", "one", None)
        self.assertTrue(arms["task_build"]["evidence"])
        self.assertIsNone(arms["task_build"]["decision"])


@unittest.skipUnless(os.environ.get("AI_MEMORY_NATIVE_RESTART_BINARY"), "requires stock binary")
class NativeSelection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.result = smoke(Path(os.environ["AI_MEMORY_NATIVE_RESTART_BINARY"]).resolve())

    def test_same_project_newer_task(self):
        r = self.result["wrong-task"]
        self.assertEqual(r["freshness"]["decision"], ["passed", "review B"])
        self.assertEqual(r["task_build"]["decision"], ["failed", "fix A"])
        self.assertEqual(r["exact"]["decision"], r["task_build"]["decision"])
        self.assertIn("notes/current.md", r["top5"])

    def test_stale_and_missing_are_not_ready(self):
        for case in ("wrong-build", "missing"):
            r = self.result[case]
            self.assertIsNone(r["task_build"]["decision"])
            self.assertIsNone(r["exact"]["decision"])
            self.assertTrue(r["historical_task_evidence"])

    def test_matching_old_result_cannot_prove_current_head(self):
        r = self.result["missing-same-build"]
        self.assertEqual(r["task_build"]["decision"], ["passed", "review old A"])
        self.assertIsNone(r["exact"]["decision"])

    def test_actual_window_and_ordinary(self):
        r = self.result["outside-top5"]
        self.assertNotIn("notes/current.md", r["top5"])
        self.assertFalse(r["task_build"]["evidence"])
        self.assertEqual(r["exact"]["decision"], ["failed", "fix A"])
        for row in self.result.values():
            self.assertEqual(row["ordinary"], "notes/compiler.md")
