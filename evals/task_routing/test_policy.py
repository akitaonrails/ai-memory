import dataclasses
import unittest

from evals.task_routing.policy import Candidate, inspect_context, select


def hit(id, kind="note", **changes):
    return dataclasses.replace(
        Candidate(id, "ws", "proj", kind, True, verified=True), **changes
    )


def ids(hits, task="coding", **options):
    return [h.id for h in select(
        hits, workspace="ws", project="proj", task=task, **options
    )]


class TaskPolicyTest(unittest.TestCase):
    def test_exact_scope_before_dedup(self):
        rows = [
            hit("a", "code", workspace="other"),
            hit("b", "code", project="proj/sibling"),
            hit("a", "note"),
            hit("a", "note"),
        ]
        self.assertEqual(ids(rows), ["a"])

    def test_coding_pins_applicable_rule_and_recent_relevant_decision(self):
        rows = [
            hit("irrelevant", "code", relevance=False),
            hit("runbook", "operations"),
            hit("other-rule", "rule", applies_to=("operations",)),
            hit("old", "decision"),
            hit("test", "test"),
            hit("code", "code"),
            hit("new", "decision", recent=True),
            hit("irrelevant-decision", "decision", recent=True, relevance=False),
            hit("rule", "rule", applies_to=("coding",), relevance=False),
        ]
        self.assertEqual(ids(rows), ["rule", "new", "test", "code", "runbook"])

    def test_mixed_preserves_native_order_after_pins(self):
        rows = [hit("note"), hit("code", "code"), hit("source", "research")]
        self.assertEqual(ids(rows, "mixed"), ["note", "code", "source"])
        self.assertEqual(ids(rows, "research"), ["source", "note", "code"])
        rows.append(hit("runbook", "operations"))
        self.assertEqual(ids(rows, "operations"), ["runbook", "note", "code", "source"])

    def test_coding_falls_back_only_within_scope(self):
        rows = [hit("foreign", "code", project="elsewhere"), hit("architecture")]
        self.assertEqual(ids(rows), ["architecture"])
        self.assertEqual(ids(rows[:1]), [])

    def test_historical_mode_does_not_promote_stale_or_unverified_rules(self):
        rows = [
            hit("obsolete", "code", superseded=True),
            hit("unknown", "test", verified=False),
            hit("obsolete-rule", "rule", superseded=True, applies_to=("coding",)),
            hit("unknown-rule", "rule", verified=False, applies_to=("operations",)),
            hit("good"),
        ]
        self.assertEqual(ids(rows), ["good"])
        self.assertEqual(ids(rows, current_facts=False), ["obsolete", "unknown", "good"])

    def test_mixed_includes_each_explicit_kind_and_global_rules(self):
        rows = [hit(kind, "rule", applies_to=(kind,))
                for kind in ("coding", "research", "operations", "mixed", "all")]
        self.assertEqual(ids(rows, "mixed"), ["coding", "research", "operations", "mixed", "all"])
        self.assertEqual(ids(rows), ["coding", "all"])

    def test_unverified_applicable_rule_fails_closed(self):
        bad_rule = hit("must", "rule", applies_to=("research",), verified=False)
        for options in ({}, {"current_facts": False}):
            with self.assertRaisesRegex(ValueError, "unverified provenance"):
                ids([hit("good", "code"), bad_rule], "mixed", **options)
        self.assertEqual(ids([bad_rule, hit("good", "code")]), ["good"])
        self.assertEqual(ids([dataclasses.replace(bad_rule, superseded=True)], "mixed"), [])

    def test_tight_coding_budget_favors_verified_code_over_pin(self):
        rows = [
            hit("decision", "decision", recent=True),
            hit("ready", "test"),
        ]
        self.assertEqual(ids(rows, limit=1), ["ready"])
        self.assertEqual(ids(rows), ["decision", "ready"])
        rule = hit("global", "rule", applies_to=("all",))
        self.assertEqual(ids([rule, *rows], limit=2), ["global", "ready"])
        self.assertEqual(ids([rows[0]], limit=1), ["decision"])

    def test_unknown_kind_cannot_be_evidence(self):
        self.assertEqual(ids([hit("malformed", "unknown"), hit("ok")]), ["ok"])

    def test_conflicting_metadata_fails_closed_for_identity(self):
        rows = [hit("duplicate", "code"), hit("duplicate", "code", superseded=True)]
        self.assertEqual(ids(rows), [])
        self.assertEqual(ids(reversed(rows), current_facts=False), [])
        with self.assertRaisesRegex(ValueError, "conflicting metadata"):
            ids([hit("r", "rule", applies_to=("coding",)), hit("r", "note")])

    def test_bound_and_empty(self):
        self.assertEqual(ids([hit("ok")], limit=0), [])
        self.assertEqual(ids([]), [])
        with self.assertRaisesRegex(ValueError, "every applicable rule"):
            ids([hit("rule", "rule", applies_to=("coding",))], limit=0)
        with self.assertRaisesRegex(ValueError, "nonnegative integer"):
            ids([], limit=-1)
        with self.assertRaisesRegex(ValueError, "unsupported explicit task"):
            ids([], task="automatic")
        with self.assertRaisesRegex(ValueError, "exact workspace"):
            select([], workspace="", project="proj", task="coding")


class InspectionTest(unittest.TestCase):
    def inspect(self, rows, **options):
        return inspect_context(rows, workspace="ws", project="proj", task="coding", **options)

    def test_unverified_rule_preserves_inspection_but_not_action(self):
        rows = [hit("note"), hit("code", "code"),
                hit("required", "rule", verified=False, applies_to=("coding",))]
        result = self.inspect(rows, authoritative_rule_ids=("required",))
        self.assertEqual([h.id for h in result.evidence], ["note", "code"])
        self.assertEqual(result.unresolved_rules, (("required", "unverified"),))
        self.assertFalse(result.can_act)

    def test_unknown_inventory_differs_from_trusted_empty_inventory(self):
        rows = [hit("code", "code")]
        unknown = self.inspect(rows)
        known = self.inspect(rows, authoritative_rule_ids=())
        self.assertEqual(unknown.evidence, known.evidence)
        self.assertFalse(unknown.inventory_known)
        self.assertFalse(unknown.can_act)
        self.assertTrue(known.inventory_known)
        self.assertTrue(known.can_act)
        self.assertFalse(self.inspect([], authoritative_rule_ids=()).can_act)

    def test_verified_rules_pin_only_with_complete_consistent_inventory(self):
        rows = [hit("code", "code"), hit("r", "rule", applies_to=("all",))]
        unknown = self.inspect(rows)
        complete = self.inspect(rows, authoritative_rule_ids=("r",))
        missing = self.inspect(rows, authoritative_rule_ids=("r", "other"))
        self.assertEqual([h.id for h in unknown.evidence], ["code"])
        self.assertEqual([h.id for h in complete.evidence], ["r", "code"])
        self.assertTrue(complete.can_act)
        self.assertEqual([h.id for h in missing.evidence], ["code"])
        self.assertEqual(missing.unresolved_rules, (("other", "missing"),))
        self.assertFalse(missing.can_act)
        over = self.inspect(rows, limit=0, authoritative_rule_ids=("r",))
        self.assertEqual(over.unresolved_rules, (("r", "over_budget"),))
        self.assertFalse(over.can_act)

    def test_scope_staleness_and_conflicting_rule_ids(self):
        rows = [
            hit("foreign", "code", project="sibling"),
            hit("stale", "code", superseded=True),
            hit("uncertain", "code", verified=False),
            hit("current", "code"),
            hit("retired", "rule", superseded=True, applies_to=("coding",)),
            hit("conflict", "rule", applies_to=("coding",)),
            hit("conflict", "note"),
            hit("missing", "rule", applies_to=("coding",), workspace="other"),
        ]
        result = self.inspect(rows, authoritative_rule_ids=("retired", "conflict", "missing"))
        self.assertEqual([h.id for h in result.evidence], ["current"])
        self.assertEqual(result.unresolved_rules, (
            ("conflict", "conflicting"), ("missing", "missing"), ("retired", "superseded"),
        ))
        self.assertFalse(result.can_act)


if __name__ == "__main__":
    unittest.main()
