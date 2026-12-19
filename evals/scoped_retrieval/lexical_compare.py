#!/usr/bin/env python3
"""Compare two lexical query forms on a frozen synthetic corpus."""
import argparse
import hashlib
import json
from itertools import groupby
from pathlib import Path
import re
import subprocess
import sys
from urllib.error import HTTPError

from benchmark import benchmark, endpoint, request_hits, score
from smoke import seed_pages, staging_server


FROZEN = Path(__file__).with_name("lexical_fixture.json")
FILLER = (
    "please tell me",
    "can you show me",
    "cho tôi hỏi",
)


def trim_polite_prefix(term):
    """Remove listed conversational prefixes, preserving the search content."""
    prefix_pattern = "|".join(re.escape(prefix) for prefix in FILLER)
    stripped = re.sub(rf"^(?:{prefix_pattern})\s+", "", term, count=1, flags=re.IGNORECASE)
    return stripped or term


def validate(data):
    workspace, project = data["workspace"], data["project"]
    paths = {row[0] for row in data["pages"]}
    if workspace != "default" or len(paths) != len(data["pages"]):
        raise ValueError("expected unique paths in the default staging workspace")
    cases = []
    ids = set()
    for case_id, group, query, relevant in data["cases"]:
        if (
            case_id in ids
            or group not in ("exact", "verbose", "degraded", "negative")
            or not query.strip()
            or bool(relevant) == (group == "negative")
            or len(set(relevant)) != len(relevant)
            or set(relevant) - paths
        ):
            raise ValueError(f"invalid frozen label: {case_id}")
        ids.add(case_id)
        cases.append(dict(id=case_id, group=group, workspace=workspace, project=project,
                          query=query, relevant=relevant, expected_empty=not relevant))
    if {case["group"] for case in cases} != {"exact", "verbose", "degraded", "negative"}:
        raise ValueError("the frozen set needs all four categories")
    return cases


def run(binary, repeats):
    raw = FROZEN.read_bytes()
    data = json.loads(raw)
    cases = validate(data)
    pages = [(data["project"], *row) for row in data["pages"]]
    pages.extend(("retrieval-sibling", *row) for row in data["sibling_pages"])
    results = {}
    for name, rewrite in (("raw", lambda term: term), ("polite_prefix_trim", trim_polite_prefix)):
        per_case = {}
        with staging_server(binary) as (opener, base, token, headers):
            seed_pages(opener, base, headers, pages)
            url = endpoint(base + "/api/v1")

            def search(case):
                request = {**case, "query": rewrite(case["query"])}
                hits, latency = request_hits(opener, url, token, request)
                if case["id"] not in per_case:
                    per_case[case["id"]] = score(case, hits)
                return hits, latency

            overall = benchmark(cases, search, repeats)
        by_group = {}
        for group, rows in groupby(sorted(cases, key=lambda row: row["group"]), key=lambda row: row["group"]):
            metrics = [per_case[row["id"]] for row in rows]
            if group == "negative":
                by_group[group] = {"cases": len(metrics), "nonempty_initial": sum(m["nonempty"] for m in metrics)}
            else:
                by_group[group] = {
                    "cases": len(metrics),
                    "recall_at_5": sum(m["recall_at_5"] for m in metrics) / len(metrics),
                    "recall_at_10": sum(m["recall_at_10"] for m in metrics) / len(metrics),
                    "mrr_at_10": sum(m["reciprocal_rank_at_10"] for m in metrics) / len(metrics),
                }
        results[name] = {"overall": overall, "groups": by_group, "first_request_by_case": per_case}
    return {"fixture_sha256": hashlib.sha256(raw).hexdigest(),
            "target_pages": len(data["pages"]), "sibling_pages": len(data["sibling_pages"]),
            "engine": "native project-scoped lexical search; no embeddings or reranker",
            "comparison": results}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if not 1 <= args.repeats <= 100:
        parser.error("--repeats must be between 1 and 100")
    try:
        result = run(args.binary.resolve(strict=True), args.repeats)
    except HTTPError as exc:
        sys.exit(f"evaluation failed: HTTP {exc.code}")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(f"evaluation failed: {exc}")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
