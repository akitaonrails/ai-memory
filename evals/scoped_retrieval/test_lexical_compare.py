import json
import unittest

from lexical_compare import FROZEN, trim_polite_prefix, validate


class LexicalComparisonTest(unittest.TestCase):
    def test_frozen_labels_are_valid_and_cover_the_classes(self):
        fixture = json.loads(FROZEN.read_text(encoding="utf-8"))
        cases = validate(fixture)
        self.assertEqual(len(cases), 18)
        self.assertEqual(len(fixture["pages"]), 16)
        self.assertEqual(sum(case["expected_empty"] for case in cases), 3)

    def test_label_cannot_point_to_a_foreign_document(self):
        fixture = json.loads(FROZEN.read_text(encoding="utf-8"))
        fixture["cases"][0][3] = ["secret-sibling.md"]
        with self.assertRaisesRegex(ValueError, "invalid frozen label"):
            validate(fixture)

    def test_rewrite_only_removes_a_leading_respectful_prefix(self):
        self.assertEqual(trim_polite_prefix("Please tell me HTTP 403"), "HTTP 403")
        self.assertEqual(trim_polite_prefix("cho tôi hỏi khôi phục chỉ mục"), "khôi phục chỉ mục")
        self.assertEqual(trim_polite_prefix("no shared key"), "no shared key")
        self.assertEqual(trim_polite_prefix("HTTP please tell me 403"), "HTTP please tell me 403")
        self.assertEqual(trim_polite_prefix("please tell me"), "please tell me")
