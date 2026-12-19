"""Compare exact native briefing payloads and costs on a disposable loopback server."""
import argparse
import json
import math
from pathlib import Path
import random
import statistics
import sys
from time import perf_counter_ns
from urllib.request import Request

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scoped_retrieval"))
from smoke import staging_server

ARMS = {"omitted": "", "false": "&settled_first=false", "true": "&settled_first=true"}
FIXTURE = (
    ("briefing-paired", "decisions/current.md", "decision", "Current decision"),
    ("briefing-paired", "_rules/always.md", "rule", "Standing rule"),
    ("briefing-paired", "failures/control.md", "gotcha", "Ordinary control"),
    ("briefing-negative", "failures/control.md", "gotcha", "No settled rows"),
    ("briefing-sibling", "decisions/foreign.md", "decision", "Sibling-only decision"),
)
EXPECTED = {("decisions/current.md", "Current decision"), ("_rules/always.md", "Standing rule")}


def request(opener, url, headers, body=None):
    req = Request(url, headers=headers, data=None if body is None else json.dumps(body).encode())
    start = perf_counter_ns()
    with opener.open(req, timeout=10) as response:
        data = response.read()
        cache = response.headers.get("Cache-Control")
    return data, (perf_counter_ns() - start) / 1e6, cache


def verify(snapshots, expected):
    ordinary = {k: v for k, v in snapshots["true"].items() if k != "settled"}
    items = snapshots["true"].get("settled")
    observed = [(row["path"], row["title"]) for row in (items or [])]
    if (set(observed) != expected or len(observed) != len(expected)
            or ("settled" in snapshots["true"]) != bool(expected)):
        raise ValueError(f"unexpected settled references: {observed}")
    if any("settled" in snapshots[arm] for arm in ("omitted", "false")):
        raise ValueError("default/false included settled")
    if not snapshots["omitted"] == snapshots["false"] == ordinary:
        raise ValueError("ordinary briefing changed")
    if expected and [row["path"] for row in ordinary["rules"]] != ["_rules/always.md"]:
        raise ValueError("standing rule not verified in ordinary rules")


def compare(binary, rounds):
    result = {}
    rng = random.Random(87921)
    with staging_server(binary) as (opener, base, _, headers):
        for project, path, kind, title in FIXTURE:
            request(opener, base + "/admin/write-page", headers,
                    dict(workspace="default", project=project, path=path,
                         title=title, body=title + " fixture body.", kind=kind))
        for project, expected in (("briefing-paired", EXPECTED), ("briefing-negative", set())):
            url = f"{base}/api/v1/workspaces/default/projects/{project}/briefing?limit=1"
            samples = {arm: [] for arm in ARMS}
            for round_idx in range(rounds + 1):
                arms = list(ARMS)
                rng.shuffle(arms)
                snapshots = {}
                for arm in arms:
                    raw, elapsed, cache = request(opener, url + ARMS[arm], headers)
                    if cache != "private, no-store":
                        raise ValueError("briefing cache policy changed")
                    snapshots[arm] = json.loads(raw)
                    if round_idx:
                        samples[arm].append((elapsed, len(raw)))
                verify(snapshots, expected)
            result[project] = {}
            for arm, observations in samples.items():
                latency = sorted(t for t, _ in observations)
                sizes = [size for _, size in observations]
                result[project][arm] = dict(samples=len(latency),
                    median_ms=statistics.median(latency),
                    p95_ms=latency[math.ceil(.95 * len(latency)) - 1],
                    bytes_min=min(sizes), bytes_max=max(sizes))
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=30)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    print(json.dumps(compare(args.binary.resolve(strict=True), args.rounds), indent=2))
