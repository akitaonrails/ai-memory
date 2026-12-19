"""Run separately with AI_MEMORY_NATIVE_RESTART_BINARY for real loopback coverage."""
import os
from pathlib import Path
import unittest

from native_restart import BUDGET, context, smoke


BINARY = os.environ.get("AI_MEMORY_NATIVE_RESTART_BINARY")


@unittest.skipUnless(BINARY, "set AI_MEMORY_NATIVE_RESTART_BINARY to a trusted stock binary")
class CheckpointRestart(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = smoke(Path(BINARY).resolve(strict=True))["cases"]

    def test_current_failure_wins_after_restart(self):
        case = self.cases["failed-after-pass"]
        self.assertEqual(case["checkpoint_only"], ["failed", "fix regression"])
        self.assertIn("notes/current.md", case["ranks"][:5])
        self.assertEqual(case["newest_stock_top5"], case["checkpoint_only"])

    def test_current_pass_wins_after_restart(self):
        case = self.cases["passed-after-fail"]
        self.assertEqual(case["checkpoint_only"], ["passed", "prepare review"])
        self.assertIn("notes/current.md", case["ranks"][:5])
        self.assertEqual(case["newest_stock_top5"], case["checkpoint_only"])

    def test_missing_head_does_not_fall_back_to_history_or_sibling(self):
        case = self.cases["missing-head"]
        self.assertIsNone(case["checkpoint_only"])
        self.assertEqual(case["stock_top1"], ["passed", "prepare review"])

    def test_ordinary_route_uses_stock_path_and_no_sibling_only_match(self):
        for case in self.cases.values():
            self.assertEqual(case["ordinary_top1"], "notes/compiler.md")
            self.assertEqual(case["sibling_only_hits"], 0)


class CompleteContext(unittest.TestCase):
    def test_oversize_record_is_refused_not_truncated(self):
        page = {"path": "notes/current.md", "body_markdown": "ơ" * BUDGET}
        self.assertIsNone(context(page))



if __name__ == "__main__":
    unittest.main()
