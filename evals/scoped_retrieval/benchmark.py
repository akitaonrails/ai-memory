#!/usr/bin/env python3
"""Read-only benchmark of AI-Memory's project-scoped search API."""
import argparse
import json
import math
import os
from pathlib import Path
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def endpoint(base):
    url = urlsplit(base)
    if (
        url.scheme not in ("http", "https")
        or not url.hostname
        or url.username is not None
        or url.query
        or url.fragment
    ):
        raise ValueError("use an absolute API base URL without credentials, query, or fragment")
    if url.scheme == "http" and url.hostname not in ("localhost", "127.0.0.1", "::1"):
        raise ValueError("HTTP is allowed only for a loopback test server; otherwise use HTTPS")
    return base.rstrip("/") + "/search"


def read_cases(path):
    cases = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(cases, list) or not cases:
        raise ValueError("fixture must be a nonempty array")
    seen = set()
    for case in cases:
        if not isinstance(case, dict):
            raise ValueError("each case must be an object")
        for key in ("id", "workspace", "project", "query"):
            if not isinstance(case.get(key), str) or not case[key].strip():
                raise ValueError(f"each case needs a nonblank {key}")
        if case["id"] in seen:
            raise ValueError("case ids must be unique")
        seen.add(case["id"])
        empty = case.get("expected_empty", False)
        relevant = case.get("relevant")
        if not isinstance(empty, bool):
            raise ValueError("expected_empty must be a JSON boolean")
        if empty:
            if relevant is not None and relevant != []:
                raise ValueError("expected_empty case cannot name relevant paths")
            continue
        if not (
            isinstance(relevant, list)
            and relevant
            and all(isinstance(p, str) and p.strip() for p in relevant)
            and len(set(relevant)) == len(relevant)
        ):
            raise ValueError("each case needs distinct project-relative relevant paths")
    return cases


def request_hits(opener, url, token, case):
    params = urlencode(
        {"workspace": case["workspace"], "project": case["project"], "q": case["query"], "limit": 10}
    )
    headers = {"Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    started = time.perf_counter_ns()
    try:
        with opener.open(Request(url + "?" + params, headers=headers), timeout=10) as response:
            wire = response.read(2_000_001)
    except HTTPError as exc:
        raise ValueError(f"case {case['id']}: HTTP {exc.code}") from None
    except (OSError, URLError):
        raise ValueError(f"case {case['id']}: request failed or timed out") from None
    elapsed_ms = (time.perf_counter_ns() - started) / 1_000_000
    if len(wire) > 2_000_000:
        raise ValueError("response exceeded 2 MB")
    hits = json.loads(wire)
    if not isinstance(hits, list) or len(hits) > 10:
        raise ValueError("API must return an array of at most 10 hits")
    return hits, elapsed_ms


def score(case, hits):
    expected = set(case.get("relevant") or [])
    paths = []
    for hit in hits:
        if not isinstance(hit, dict) or not isinstance(hit.get("path"), str) or not hit["path"]:
            raise ValueError("API returned a malformed hit")
        if (hit.get("workspace"), hit.get("project")) != (case["workspace"], case["project"]):
            raise ValueError(f"case {case['id']}: out-of-scope search result; aborting")
        paths.append(hit["path"])
    if case.get("expected_empty", False):
        return {"nonempty": bool(paths)}
    reciprocal = next((1 / i for i, path in enumerate(paths, 1) if path in expected), 0.0)
    return {
        "recall_at_5": len(expected.intersection(paths[:5])) / len(expected),
        "recall_at_10": len(expected.intersection(paths[:10])) / len(expected),
        "reciprocal_rank_at_10": reciprocal,
        "duplicate_hits": len(paths) - len(set(paths)),
    }


def percentiles(samples):
    ordered = sorted(samples)
    return {
        f"p{p}_ms": round(ordered[math.ceil(len(ordered) * p / 100) - 1], 3)
        for p in (50, 95, 99)
    }


def mean_metric(samples, key):
    return sum(s[key] for s in samples) / len(samples) if samples else None


def benchmark(cases, search, repeats):
    first, repeated, samples = [], [], []
    negatives = sum(case.get("expected_empty", False) for case in cases)
    false_positives = 0
    for case in cases:
        for i in range(repeats + 1):
            hits, elapsed = search(case)
            metrics = score(case, hits)
            if case.get("expected_empty", False):
                false_positives += metrics["nonempty"]
            elif i == 0:
                samples.append(metrics)
            if i:
                repeated.append(elapsed)
            else:
                first.append(elapsed)
    return {
        "cases": len(cases),
        "repeats_per_case": repeats,
        "first_request": percentiles(first),
        "repeated_request": percentiles(repeated),
        "positive_cases": len(samples),
        "mean_recall_at_5": mean_metric(samples, "recall_at_5"),
        "mean_recall_at_10": mean_metric(samples, "recall_at_10"),
        "mrr_at_10": mean_metric(samples, "reciprocal_rank_at_10"),
        "negative_cases": negatives,
        "negative_requests": negatives * (repeats + 1),
        "negative_false_positive_requests": false_positives,
        "negative_false_positive_rate": false_positives / (negatives * (repeats + 1)) if negatives else None,
        "first_request_duplicate_hits": sum(s["duplicate_hits"] for s in samples),
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", required=True, type=Path)
    parser.add_argument("--api-base", default="http://127.0.0.1:8080/api/v1")
    parser.add_argument("--repeats", default=5, type=int)
    args = parser.parse_args(argv)
    if not 1 <= args.repeats <= 100:
        parser.error("--repeats must be between 1 and 100")
    try:
        url = endpoint(args.api_base)
        cases = read_cases(args.fixture)
        opener = build_opener(ProxyHandler({}), NoRedirect())
        token = os.environ.get("AI_MEMORY_BENCH_TOKEN")
        report = benchmark(cases, lambda case: request_hits(opener, url, token, case), args.repeats)
    except (OSError, ValueError) as exc:
        print(f"benchmark failed: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
