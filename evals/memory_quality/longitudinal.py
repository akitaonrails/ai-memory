"""Score ranked evidence IDs against fixed as-of, viewer-specific dev judgments."""

import argparse
import json
from pathlib import Path


def score(fixture, predictions, k):
    if type(k) is not int or k < 1:
        raise ValueError("k must be a positive integer")
    cases = fixture["cases"]
    if not cases or len({case["id"] for case in cases}) != len(cases):
        raise ValueError("fixture must contain uniquely named cases")
    if not isinstance(predictions, dict) or set(predictions) != {case["id"] for case in cases}:
        raise ValueError("predictions must cover exactly the fixture cases")

    rows = {}
    for case in cases:
        case_id = case["id"]
        labels = case["judgments"]
        rankings = predictions[case_id]
        if not isinstance(rankings, list) or any(not isinstance(item, str) for item in rankings):
            raise ValueError(f"{case_id}: expected an ordered list of evidence IDs")
        if set(rankings) - labels.keys():
            raise ValueError(f"{case_id}: unexpected evidence IDs")
        expected_roots = {
            item["root"] for item in labels.values() if item["kind"] == "support"
        }
        expected_conflicts = {
            evidence_id for evidence_id, item in labels.items() if item["kind"] == "conflict"
        }
        top = rankings[:k]
        roots = {
            labels[item]["root"] for item in top if labels[item]["kind"] == "support"
        }
        conflicts = expected_conflicts.intersection(top)
        rows[case_id] = {
            "independent_support_at_k": [len(roots), len(expected_roots)],
            "active_conflicts_at_k": [len(conflicts), len(expected_conflicts)],
            "stale_at_k": sum(labels[item]["kind"] == "stale" for item in top),
            "irrelevant_at_k": sum(labels[item]["kind"] == "irrelevant" for item in top),
            # Scope is not a rank-quality tradeoff. Inspect the whole submitted ranking.
            "out_of_scope_any_rank": sum(labels[item]["kind"] == "out_of_scope" for item in rankings),
            "duplicate_ids_at_k": len(top) - len(set(top)),
        }
    return {"k": k, "cases": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("predictions", type=Path)
    parser.add_argument("--k", type=int, default=3)
    args = parser.parse_args()
    try:
        fixture = json.loads(Path(__file__).with_name("timeline.json").read_text(encoding="utf-8"))
        predictions = json.loads(args.predictions.read_text(encoding="utf-8"))
        report = score(fixture, predictions, args.k)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
