from dataclasses import dataclass
import unittest

from evals.task_routing.compare import evaluate


@dataclass(frozen=True)
class Candidate:
    id: str
    workspace: str
    project: str
    kind: str
    relevance: float
    verified: bool
    superseded: bool
    applies_to: tuple
    recent: bool


def case(id, stratum="long"):
    def row(i, score, **attrs):
        return dict(id=i, workspace_id="w", project_id="p", kind="fact",
                    relevance=score, **attrs)

    rows = [row("other_project", 1), row("decoy", 0.9), row("stale", 0.8, superseded=True),
            row("fact", 0.3), row("rule", 0.2)]
    rows[0]["project_id"] = "other"
    rows[-1]["kind"] = "rule"
    return dict(id=id, stratum=stratum, workspace_id="w", project_id="p", task_type="coding",
                limit=2, candidates=rows, expected=dict(
                    relevant_ids=["fact"], required_rule_ids=["rule"],
                    forbidden_ids=["stale", "other_project"]))


def data(*cases):
    return dict(schema_version=1, cases=cases)


def ideal(candidates, **_):
    return tuple(c for c in candidates if c.id in ("fact", "rule"))


class CompareTest(unittest.TestCase):
    def test_positive_has_scope_and_two_baselines(self):
        report = evaluate(data(case("r", "routine"), case("l1"), case("l2")), Candidate, ideal)
        self.assertFalse(report["gate"]["passed"])
        r = report["cases"][0]
        self.assertEqual(r["relevance"]["ids"], ["decoy", "stale"])
        self.assertEqual(r["fresh_relevance"]["ids"], ["decoy", "fact"])
        self.assertEqual(r["fresh_relevance"]["mrr"], 0.5)
        self.assertEqual(r["routing"]["mrr"], 1.0)
        # A neutral baseline with one relevant hit leaves no room for recall gain.
        self.assertFalse(report["gate"]["checks"]["material_long_gain"])

    def test_external_orders_do_not_invent_misses(self):
        report = evaluate(data(case("x")), Candidate, ideal, {"x": ["decoy", "rule"]})
        self.assertEqual(report["mode"], "external_order_offline_rerank")
        self.assertFalse(report["native_benchmark"])
        self.assertEqual(report["cases"][0]["routing"]["recall"], 0)
        self.assertEqual(report["cases"][0]["routing"]["ids"], ["rule"])

    def test_harms_and_budget_are_counted(self):
        def unsafe(pool, **_):
            return (pool[3], pool[0], pool[0], pool[2])
        report = evaluate(data(case("r", "routine"), case("l")), Candidate, unsafe)
        metrics = report["cases"][0]["routing"]
        self.assertEqual(metrics["duplicates"], 1)
        self.assertEqual(metrics["budget_excess"], 2)
        self.assertEqual(metrics["out_of_scope"], ["other_project"])
        self.assertEqual(metrics["unexpected_stale"], ["stale"])
        self.assertEqual(metrics["missing_rules"], ["rule"])
        self.assertFalse(report["gate"]["passed"])
        self.assertEqual(report["cases"][0]["vs_fresh_relevance"], "tradeoff")

    def test_labels_and_external_ids_are_validated(self):
        with self.assertRaisesRegex(ValueError, "unmapped"):
            evaluate(data(case("x")), Candidate, ideal, {"x": ["absent"]})
        invalid = case("x")
        invalid["expected"]["relevant_ids"] = ["other_project"]
        with self.assertRaisesRegex(ValueError, "overlap"):
            evaluate(data(invalid), Candidate, ideal)

    def test_gate_distinguishes_routine_loss_and_material_gain(self):
        r = case("r", "routine")
        longs = [case("l1"), case("l2")]
        for c in longs:
            c["candidates"].append(dict(c["candidates"][1], id="decoy2", relevance=0.85))
        self.assertTrue(evaluate(data(r, *longs), Candidate, ideal)["gate"]["passed"])
        def miss_routine(pool, **_):
            if not any(c.id == "decoy2" for c in pool):
                return ()
            return ideal(pool)
        gated = evaluate(data(r, *longs), Candidate, miss_routine)["gate"]
        self.assertFalse(gated["checks"]["no_routine_regression"])
        self.assertTrue(gated["checks"]["material_long_gain"])

    def test_policy_rejection_is_visible_and_does_not_stop_suite(self):
        def reject_small_pool(pool, **params):
            if params["task"] == "mixed":
                raise ValueError("unverified rule")
            return ideal(pool)
        invalid = case("r", "routine")
        invalid["task_type"] = "mixed"
        r = evaluate(data(invalid, case("l")), Candidate, reject_small_pool)
        self.assertFalse(r["gate"]["checks"]["no_policy_rejections"])
        self.assertEqual(r["cases"][0]["routing_rejection"], "unverified rule")
        self.assertEqual(r["cases"][1]["routing"]["ids"], ["fact", "rule"])


    def test_inspection_has_no_gold_inventory_and_never_passes_gate(self):
        from types import SimpleNamespace

        def inspect(pool, *, authoritative_rule_ids, **params):
            self.assertIsNone(authoritative_rule_ids)
            self.assertNotIn("current_facts", params)
            return SimpleNamespace(evidence=tuple(c for c in pool if c.id == "fact"),
                                   unresolved_rules=(("rule", "unverified"),),
                                   inventory_known=False, can_act=False)

        def strict(*args, **kwargs):
            self.fail("inspection must not invoke strict routing")

        report = evaluate(data(case("r", "routine")), Candidate, strict, inspect=inspect)
        self.assertEqual(report["selection"], "read_only_inspection")
        self.assertFalse(report["gate"]["passed"])
        self.assertEqual(report["cases"][0]["routing"]["recall"], 1.0)
        self.assertEqual(report["cases"][0]["routing"]["missing_rules"], ["rule"])
        self.assertEqual(report["strata"]["routine"]["inspection"],
                         {"readiness_blocked_cases": 1, "unresolved_rule_count": 1})
