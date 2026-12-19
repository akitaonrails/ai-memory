import json
from pathlib import Path
import unittest

from longitudinal import score


HERE = Path(__file__).parent


class TimelineTests(unittest.TestCase):
    def setUp(self):
        self.fixture = json.loads((HERE / "timeline.json").read_text(encoding="utf-8"))
        self.predictions = json.loads((HERE / "example_predictions.json").read_text(encoding="utf-8"))

    def run_case(self, case, ids, k=3):
        self.predictions[case] = ids
        return score(self.fixture, self.predictions, k)["cases"][case]

    def test_example_recovers_all_expected_evidence(self):
        for row in score(self.fixture, self.predictions, 3)["cases"].values():
            for metric, value in row.items():
                if isinstance(value, list):
                    self.assertEqual(value[0], value[1], metric)
                else:
                    self.assertEqual(value, 0, metric)

    def test_paraphrases_do_not_corroborate(self):
        row = self.run_case("day-30-maintainer", ["bench-v1", "bench-v1-paraphrase", "bench-v1"])
        self.assertEqual(row["independent_support_at_k"], [1, 2])
        self.assertEqual(row["duplicate_ids_at_k"], 1)

    def test_supersession_and_live_conflict_have_separate_signals(self):
        row = self.run_case("day-90-maintainer", ["bench-v1", "bench-v2", "decision-v2", "field-v1"])
        self.assertEqual(row["stale_at_k"], 1)
        self.assertEqual(row["independent_support_at_k"], [2, 2])
        self.assertEqual(row["active_conflicts_at_k"], [0, 1])

    def test_viewer_scope_checked_beyond_top_k(self):
        row = self.run_case("day-90-reader", ["bench-v2", "field-v1", "decision-v2", "sibling-bench"], 2)
        self.assertEqual(row["out_of_scope_any_rank"], 2)
        self.assertEqual(row["independent_support_at_k"], [1, 1])

    def test_moved_source_and_retired_conflict(self):
        row = self.run_case("day-365-maintainer", ["bench-v2", "field-v1", "field-v2"])
        self.assertEqual(row["out_of_scope_any_rank"], 1)
        self.assertEqual(row["stale_at_k"], 1)
        self.assertEqual(row["independent_support_at_k"], [1, 2])
        self.assertEqual(row["active_conflicts_at_k"], [0, 0])

    def test_rejects_unknown_evidence_and_incomplete_exports(self):
        with self.assertRaisesRegex(ValueError, "unexpected evidence"):
            self.run_case("day-90-reader", ["unlabeled"])
        with self.assertRaisesRegex(ValueError, "exactly"):
            score(self.fixture, {}, 3)


if __name__ == "__main__":
    unittest.main()
