import os
from pathlib import Path
import unittest

from lifecycle import ACTIVE, CONFLICT, ROUTINE, STALE, SUPPORT, compare, native_smoke


class TestLifecycle(unittest.TestCase):
    def test_old_effective_decision_survives_newer_withdrawal(self):
        report = compare([STALE, SUPPORT, ACTIVE, CONFLICT])
        self.assertEqual(report["recent_first"], [STALE])
        self.assertEqual(report["view"]["evidence"], [SUPPORT, ACTIVE, CONFLICT])
        self.assertEqual(report["quality"]["current-view"]["stale_at_k"], 0)
        self.assertEqual(report["quality"]["stock-window"]["stale_at_k"], 1)
        self.assertEqual(report["quality"]["stock-window"]["independent_support_at_k"], [2, 2])

    def test_conflict_prevents_treating_support_as_settled(self):
        report = compare([ACTIVE, SUPPORT, CONFLICT])
        self.assertEqual(report["view"]["status"], "review_conflict")
        self.assertEqual(report["quality"]["current-view"]["active_conflicts_at_k"], [1, 1])

    def test_out_of_window_evidence_is_not_invented(self):
        report = compare([STALE, SUPPORT, CONFLICT, ACTIVE], k=2)
        self.assertEqual(report["view"], {"status": "evidence_only", "evidence": [SUPPORT]})
        self.assertEqual(report["quality"]["current-view"]["active_conflicts_at_k"], [0, 1])
        self.assertEqual(report["quality"]["current-view"]["independent_support_at_k"], [1, 2])

    def test_unknown_and_duplicate_rank_cannot_add_evidence(self):
        with self.assertRaises(ValueError):
            compare(["decisions/unlabeled.md"])
        report = compare([ACTIVE, ACTIVE, STALE])
        self.assertEqual(report["view"]["evidence"], [ACTIVE])

    def test_only_withdrawn_evidence_reports_insufficient(self):
        report = compare([STALE])
        self.assertEqual(report["view"], {"status": "insufficient_evidence", "evidence": []})



@unittest.skipUnless(os.getenv("AI_MEMORY_NATIVE_RESTART_BINARY"),
                     "no pinned native binary supplied")
class TestNativeLifecycle(unittest.TestCase):
    def test_native_search_and_read_only_lifecycle_view(self):
        binary = Path(os.environ["AI_MEMORY_NATIVE_RESTART_BINARY"]).resolve(strict=True)
        report = native_smoke(binary)
        self.assertIn(ACTIVE, report["window"])
        self.assertIn(STALE, report["window"])
        self.assertIn(SUPPORT, report["window"])
        self.assertIn(CONFLICT, report["window"])
        self.assertEqual(report["recent_first"], [STALE])
        self.assertIn(ACTIVE, report["view"]["evidence"])
        self.assertIn(SUPPORT, report["view"]["evidence"])
        self.assertEqual(report["quality"]["current-view"]["independent_support_at_k"], [2, 2])
        self.assertNotIn(STALE, report["view"]["evidence"])
        self.assertEqual(report["view"]["status"], "review_conflict")
        self.assertEqual(report["ordinary"][0], ROUTINE)
        self.assertEqual(report["sibling_only_hits"], 0)
        self.assertTrue(report["seeded_versions_unchanged"])


if __name__ == "__main__":
    unittest.main()
