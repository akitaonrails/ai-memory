"""Offline paired top-K comparison; never a native search or production benchmark."""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
from statistics import mean


def relevance_only(candidates, *, workspace, project, limit, current_facts,
                   exclude_superseded=False, **_):
    """Same input pool, exact scope, stable descending relevance, and same K."""
    eligible = (c for c in candidates if c.workspace == workspace and c.project == project
                and not (exclude_superseded and current_facts and c.superseded))
    return tuple(sorted(eligible, key=lambda c: -c.relevance)[:limit])


def quality(case, candidates, selected, limit):
    expected = case["expected"]
    relevant = set(expected["relevant_ids"])
    rules = set(expected["required_rule_ids"])
    forbidden = set(expected["forbidden_ids"])
    by_id = {c.id: c for c in candidates}
    ids = [c.id for c in selected]
    hits = set(ids)
    unknown = hits - by_id.keys()
    wrong_scope = {i for i in hits & by_id.keys()
                   if (by_id[i].workspace, by_id[i].project) !=
                   (case["workspace_id"], case["project_id"])}
    stale = {i for i in hits & by_id.keys() if by_id[i].superseded}
    return {
        "ids": ids,
        "recall": len(hits & relevant) / len(relevant) if relevant else None,
        "mrr": next((1 / rank for rank, i in enumerate(ids, 1) if i in relevant), 0.0)
        if relevant else None,
        "missing_rules": sorted(rules - hits),
        "rules_required": len(rules),
        "required_rules_recall": len(rules & hits) / len(rules) if rules else None,
        "forbidden": sorted(hits & forbidden),
        "out_of_scope": sorted(wrong_scope),
        "stale": sorted(stale),
        "unexpected_stale": sorted(stale) if case.get("current_facts", True) else [],
        "unknown": sorted(unknown),
        "duplicates": len(ids) - len(hits),
        "output_count": len(ids),
        "budget_excess": max(0, len(ids) - limit),
    }


def preference(base, routed):
    """Pareto comparison: output count itself has no preferred direction."""
    deltas = [routed[key] - base[key] for key in ("recall", "mrr")
              if base[key] is not None]
    deltas.extend(len(base[key]) - len(routed[key]) for key in
                  ("missing_rules", "forbidden", "out_of_scope", "unexpected_stale", "unknown"))
    deltas.extend(base[key] - routed[key] for key in ("duplicates", "budget_excess"))
    if any(d > 0 for d in deltas):
        return "tradeoff" if any(d < 0 for d in deltas) else "routing_dominates"
    return "baseline_dominates" if any(d < 0 for d in deltas) else "tie"


def check_case(case):
    if case["stratum"] not in ("routine", "long"):
        raise ValueError(f"{case['id']}: unexpected stratum")
    rows = case["candidates"]
    by_id = {c["id"]: c for c in rows}
    if len(by_id) != len(rows):
        raise ValueError(f"{case['id']}: duplicate candidate ID")
    expected = case["expected"]
    for key in ("relevant_ids", "required_rule_ids", "forbidden_ids"):
        values = expected[key]
        if len(set(values)) != len(values) or not set(values) <= by_id.keys():
            raise ValueError(f"{case['id']}: invalid {key}")
    favored = set(expected["relevant_ids"]) | set(expected["required_rule_ids"])
    if favored & set(expected["forbidden_ids"]):
        raise ValueError(f"{case['id']}: expected and forbidden overlap")
    if any((by_id[i]["workspace_id"], by_id[i]["project_id"]) !=
           (case["workspace_id"], case["project_id"]) for i in favored):
        raise ValueError(f"{case['id']}: expected ID outside requested scope")
    limit = case.get("limit", 5)
    if type(limit) is not int or limit < 0:
        raise ValueError(f"{case['id']}: invalid limit")


def candidate_kwargs(row):
    # Fixture vocabulary bridge: lifecycle status alone is not provenance.
    # Explicit provenance overrides the literal verified synthetic status.
    kind = row["kind"]
    if kind == "evidence":
        kind = {"coding": "code", "research": "research",
                "operations": "operations"}.get(row.get("task_type"), "note")
    if kind == "checkpoint":
        kind = "operations"
    return dict(id=row["id"], workspace=row["workspace_id"], project=row["project_id"],
                kind=kind, relevance=row["relevance"],
                verified=row.get("verified", row.get("status") == "verified"),
                superseded=row.get("superseded", row.get("status") == "superseded"),
                applies_to=tuple(row.get("applies_to", ())), recent=row.get("recent", False))


def summarize(rows, arm):
    observations = [r[arm] for r in rows]
    def macro(key):
        values = [r[key] for r in observations if r[key] is not None]
        return mean(values) if values else None
    return {**{k: macro(k) for k in ("recall", "mrr", "required_rules_recall", "output_count")},
            **{k: sum(len(r[k]) for r in observations) for k in
               ("missing_rules", "forbidden", "out_of_scope", "stale", "unexpected_stale", "unknown")},
            **{k: sum(r[k] for r in observations) for k in ("duplicates", "budget_excess")}}


def evaluate(data, make_candidate, route, orders=None, *, inspect=None):
    cases = data["cases"]
    if data["schema_version"] != 1 or len({c["id"] for c in cases}) != len(cases):
        raise ValueError("expected schema_version 1 and unique case IDs")
    if orders is not None and set(orders) != {c["id"] for c in cases}:
        raise ValueError("external ranked orders must cover every case exactly once")
    rows = []
    arms = ("relevance", "fresh_relevance", "routing")
    for case in cases:
        check_case(case)
        kwargs = [candidate_kwargs(c) for c in case["candidates"]]
        full = tuple(make_candidate(**c) for c in kwargs)
        pool = tuple(sorted(full, key=lambda c: -c.relevance))
        if orders is not None:
            order = orders[case["id"]]
            by_id = {c["id"]: c for c in kwargs}
            if not isinstance(order, list) or len(set(order)) != len(order) or not set(order) <= by_id.keys():
                raise ValueError(f"{case['id']}: duplicate or unmapped external result")
            # No fallback to fixture candidates for native misses; ground truth is unchanged.
            pool = tuple(make_candidate(**{**by_id[i], "relevance": 1 - j / len(order)})
                         for j, i in enumerate(order))
        params = dict(workspace=case["workspace_id"], project=case["project_id"], task=case["task_type"],
                      limit=case.get("limit", 5), current_facts=case.get("current_facts", True))
        rejection = None
        inspection = None
        try:
            if inspect is None:
                routed = route(pool, **params)
            else:
                inspection = inspect(pool, workspace=params["workspace"], project=params["project"],
                                     task=params["task"], limit=params["limit"],
                                     authoritative_rule_ids=None)
                routed = inspection.evidence
        except ValueError as exc:
            routed, rejection = (), str(exc)
        results = [relevance_only(pool, **params),
                   relevance_only(pool, exclude_superseded=True, **params),
                   routed]
        row = dict(id=case["id"], stratum=case["stratum"], limit=params["limit"],
                   candidate_pool_count=len(pool), relevant_pool_count=len(
                       {c.id for c in pool} & set(case["expected"]["relevant_ids"])))
        row["routing_rejection"] = rejection
        if inspect is not None:
            unresolved = list(inspection.unresolved_rules) if inspection else []
            row["inspection"] = {
                "inventory_known": bool(inspection and inspection.inventory_known),
                "readiness_blocked": not bool(inspection and inspection.can_act),
                "unresolved_rules": unresolved,
                "unresolved_rule_count": len(unresolved),
            }
        row.update({arm: quality(case, pool, items, params["limit"])
                    for arm, items in zip(arms, results)})
        row["vs_relevance"] = preference(row["relevance"], row["routing"])
        row["vs_fresh_relevance"] = preference(row["fresh_relevance"], row["routing"])
        rows.append(row)

    strata = {}
    for name in ("routine", "long"):
        group = [r for r in rows if r["stratum"] == name]
        strata[name] = {"cases": len(group), **{arm: summarize(group, arm) for arm in arms},
                        **{key: dict(Counter(r[key] for r in group))
                           for key in ("vs_relevance", "vs_fresh_relevance")}}
        if inspect is not None:
            strata[name]["inspection"] = {
                "readiness_blocked_cases": sum(r["inspection"]["readiness_blocked"] for r in group),
                "unresolved_rule_count": sum(r["inspection"]["unresolved_rule_count"] for r in group),
            }
    return {"mode": "external_order_offline_rerank" if orders is not None else "synthetic_relevance_proxy",
            "native_benchmark": False, "strata": strata, "cases": rows,
            "selection": "read_only_inspection" if inspect is not None else "strict_routing",
            "gate": ({"passed": False, "reason": "Inspection has no authoritative inventory and cannot pass a readiness gate."}
                     if inspect is not None else gate(rows))}


def gate(rows):
    """Predefined dev gate; never permission to enable a default or ship."""
    routine = [r for r in rows if r["stratum"] == "routine"]
    long = [r for r in rows if r["stratum"] == "long"]
    comparable_long = [r for r in long if r["routing"]["recall"] is not None]
    credible_gain = [r for r in long if r["vs_fresh_relevance"] == "routing_dominates"]
    harms = ("forbidden", "out_of_scope", "unexpected_stale", "unknown", "duplicates", "budget_excess")
    no_routine_regression = all(r[k] in ("tie", "routing_dominates") for r in routine
                                for k in ("vs_relevance", "vs_fresh_relevance"))
    keys = ("recall", "mrr")
    long_deltas = {k: mean(r["routing"][k] - r["fresh_relevance"][k] for r in comparable_long)
                   if comparable_long else None for k in keys}
    checks = {"both_strata_present": bool(routine and comparable_long),
              "no_routine_regression": no_routine_regression,
              "no_policy_rejections": not any(r["routing_rejection"] for r in rows),
              "no_unsafe_routed_outputs": not any(r["routing"][k] for r in rows for k in harms),
              "no_missing_routed_rules": not any(r["routing"]["missing_rules"] for r in rows),
              "material_long_gain": bool(len(credible_gain) >= 2 and long_deltas["recall"] is not None
                                         and long_deltas["recall"] >= 0.10 and long_deltas["mrr"] >= 0)}
    return {"passed": all(checks.values()), "checks": checks,
            "long_deltas_vs_fresh_relevance": long_deltas,
            "thresholds": {"minimum_long_dominances": 2, "minimum_long_macro_recall_gain": 0.10,
                           "minimum_long_macro_mrr_gain": 0.0}}


def main(argv=None):
    from evals.task_routing.policy import Candidate, inspect_context, select
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", type=Path, default=Path(__file__).with_name("cases.json"))
    parser.add_argument("--orders", type=Path, help="JSON map case ID -> ranked candidate IDs")
    parser.add_argument("--gate", action="store_true", help="exit 1 if this dev gate does not pass")
    parser.add_argument("--inspection", action="store_true",
                        help="measure read-only evidence without an authoritative rule inventory")
    args = parser.parse_args(argv)
    if args.inspection and args.gate:
        parser.error("--gate is for strict routing, not read-only inspection")
    raw = args.fixture.read_bytes()
    ranks = args.orders.read_bytes() if args.orders else None
    report = evaluate(json.loads(raw), Candidate, select, json.loads(ranks) if ranks is not None else None,
                      inspect=inspect_context if args.inspection else None)
    report["fixture_sha256"] = sha256(raw).hexdigest()
    if ranks is not None:
        report["external_orders_sha256"] = sha256(ranks).hexdigest()
    print(json.dumps(report, indent=2, sort_keys=True, allow_nan=False))
    return int(args.gate and not report["gate"]["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
