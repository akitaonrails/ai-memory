"""Offline scorer regressions; the native comparison is an explicit separate run."""
from copy import deepcopy
import unittest

from compare import EXPECTED, verify


class ContractTest(unittest.TestCase):
    def snapshot(self):
        ordinary = {"rules": [{"path": "_rules/always.md"}],
                    "recent": [{"path": "failures/control.md"}]}
        arms = {arm: deepcopy(ordinary) for arm in ("omitted", "false", "true")}
        arms["true"]["settled"] = [dict(path=path, title=title) for path, title in sorted(EXPECTED)]
        return arms

    def test_opt_in_does_not_replace_ordinary_sections(self):
        verify(self.snapshot(), EXPECTED)
        arms = self.snapshot()
        arms["true"]["recent"] = []
        with self.assertRaisesRegex(ValueError, "ordinary briefing changed"):
            verify(arms, EXPECTED)

    def test_negative_omits_even_empty_field(self):
        arms = dict(omitted={}, false={}, true={})
        verify(arms, set())
        arms["true"]["settled"] = []
        with self.assertRaisesRegex(ValueError, "unexpected settled references"):
            verify(arms, set())

    def test_sibling_and_duplicate_are_rejected(self):
        for row in ({"path": "decisions/foreign.md", "title": "Sibling-only decision"},
                    {"path": "decisions/current.md", "title": "Current decision"}):
            with self.subTest(row=row):
                arms = self.snapshot()
                arms["true"]["settled"].append(row)
                with self.assertRaisesRegex(ValueError, "unexpected settled references"):
                    verify(arms, EXPECTED)

    def test_false_and_omitted_never_expose_settled(self):
        for arm in ("false", "omitted"):
            with self.subTest(arm=arm):
                arms = self.snapshot()
                arms[arm]["settled"] = []
                with self.assertRaisesRegex(ValueError, "default/false included settled"):
                    verify(arms, EXPECTED)


if __name__ == "__main__":
    unittest.main()
