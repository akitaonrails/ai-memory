#!/usr/bin/env python3
"""Capture stock lexical rank lists for offline routing replay (not candidate gain).

Run with --binary pointing to the old stock executable built at c2ed139:
    python3 -B evals/task_routing/native_orders.py --binary /path/to/ai-memory > orders.json

The executable is trusted local input; this script does not verify its provenance.
Stdout is a case ID to ordered candidate IDs JSON map, not a score report.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
from urllib.error import HTTPError

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parent / d) for d in ("paired_bench", "scoped_retrieval")]
from benchmark import endpoint, request_hits, score
from run import isolated_process_context
from smoke import seed_pages, staging_server


def plan(fixture):
    if fixture.get("schema_version") != 1 or fixture.get("origin") != "synthetic_dev":
        raise ValueError("expected the version-1 synthetic fixture")
    pages, queries, paths = [], [], {}
    for i, case in enumerate(fixture["cases"], start=1):
        case_id = case["id"]
        if case_id in paths:
            raise ValueError("duplicate case ID")
        project = f"task-routing-{i:02d}"
        mapping = paths[case_id] = {}
        queries.append(dict(id=case_id, workspace="default", project=project, query=case["query"]))
        for candidate in case["candidates"]:
            if any(candidate[k] != case[k] for k in ("workspace_id", "project_id")):
                continue
            cid = candidate["id"]
            if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", cid):
                raise ValueError("invalid candidate slug")
            directory = "decisions" if candidate["kind"] == "decision" else "notes"
            path = f"{directory}/{cid}.md"
            if cid in mapping.values():
                raise ValueError("duplicate in-scope candidate ID")
            mapping[path] = cid
            pages.append((project, path, candidate["title"], candidate["text"]))
    return pages, queries, paths


def capture(binary, fixture):
    pages, queries, paths = plan(fixture)
    orders = {}
    with isolated_process_context(), staging_server(binary) as (opener, base, token, headers):
        seed_pages(opener, base, headers, pages)
        for query in queries:
            hits, _ = request_hits(opener, endpoint(base + "/api/v1"), token, query)
            score(dict(query, expected_empty=True), hits)  # Reuse the stock driver's result shape and scope checks.
            mapping = paths[query["id"]]
            if any(hit["path"] not in mapping for hit in hits):
                raise ValueError(f"case {query['id']}: unexpected result path")
            ordered = [mapping[hit["path"]] for hit in hits]
            if len(ordered) != len(set(ordered)):
                raise ValueError(f"case {query['id']}: duplicate result ID")
            orders[query["id"]] = ordered
    return orders


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    try:
        fixture = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
        orders = capture(args.binary.resolve(strict=True), fixture)
    except HTTPError as exc:
        sys.exit(f"native-order capture failed: HTTP {exc.code}")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(f"native-order capture failed: {exc}")
    print(json.dumps(orders, indent=2))


if __name__ == "__main__":
    main()
