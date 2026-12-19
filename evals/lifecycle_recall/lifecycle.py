"""Synthetic lifecycle view over one fixed ranked window, not a server policy."""
import argparse
import json
from pathlib import Path
import sys

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS / "memory_quality"))
from longitudinal import score

ACTIVE = "decisions/bounded-rollout.md"
STALE = "decisions/withdrawn-trial.md"
SUPPORT = "notes/verification.md"
CONFLICT = "notes/field-exception.md"
ROUTINE = "notes/cli-reminder.md"
PROJECT = "lifecycle-dev"
SIBLING = "lifecycle-sibling"
QUERY = "cadmium migration rollout"
ROUTINE_QUERY = "zirconium cli reminder"
SIBLING_ONLY = "siblingonlyobsidian"

# Simulated authoritative manifest, kept out of the indexed corpus. Age is
# logical publication order, not elapsed time or a search response field.
# Eligibility is independent of age. Both decisions once had evidence.
MANIFEST = {
    ACTIVE: (10, "effective"),
    SUPPORT: (20, "effective"),
    CONFLICT: (30, "conflict"),
    STALE: (40, "superseded"),
}
EXPECTED = {
    "cases": [{
        "id": "current-view",
        "judgments": {
            ACTIVE: {"kind": "support", "root": "design"},
            SUPPORT: {"kind": "support", "root": "test"},
            CONFLICT: {"kind": "conflict"},
            STALE: {"kind": "stale"},
        },
    }],
}
PAGES = [
    (PROJECT, ACTIVE, QUERY, "Bounded rollout decision; raw result retained."),
    (PROJECT, STALE, QUERY, "Trial rollout decision; historical record retained."),
    (PROJECT, SUPPORT, QUERY, "Routine test captured a bounded rollout."),
    (PROJECT, CONFLICT, QUERY, "Field observation conflicts with the presumed rollout limit."),
    (PROJECT, ROUTINE, ROUTINE_QUERY, "Check local command help first."),
    (SIBLING, ACTIVE, QUERY, SIBLING_ONLY),
]


def compare(ranks, k=5):
    if type(k) is not int or k < 1:
        raise ValueError("k must be a positive integer")
    if not isinstance(ranks, list) or any(not isinstance(path, str) or path not in MANIFEST
                                          for path in ranks):
        raise ValueError("ranked paths must come from the scoped synthetic manifest")
    # Both policies consume exactly the same observed window. Deduplication
    # does not backfill beyond that window, which would buy extra evidence.
    observed = list(dict.fromkeys(ranks[:k]))
    recent = sorted(observed, key=lambda path: -MANIFEST[path][0])[:1]
    evidence = [path for path in observed if MANIFEST[path][1] != "superseded"]
    conflict = any(MANIFEST[path][1] == "conflict" for path in evidence)
    status = ("review_conflict" if conflict else
              "evidence_only" if evidence else "insufficient_evidence")
    quality = {
        name: score(EXPECTED, {"current-view": paths}, k)["cases"]["current-view"]
        for name, paths in {"stock-window": ranks[:k], "recent-first": recent,
                            "current-view": evidence}.items()
    }
    return {"window": observed, "recent_first": recent, "quality": quality,
            "view": {"status": status, "evidence": evidence}}


def native_smoke(binary):
    # Deliberately reuse the native harness. No new provider, server API, or
    # data store. The only writes are the disposable corpus setup.
    sys.path.insert(0, str(EVALS / "task_continuity"))
    from native_restart import resolve, search, seed_pages, staging_server

    with staging_server(binary) as (opener, base, token, headers):
        seed_pages(opener, base, headers, PAGES)

        def versions():
            snapshot = {}
            for project, path, _, _ in PAGES:
                page = resolve(opener, base, headers, project, path)
                if page is None:
                    raise ValueError("seeded page unavailable")
                snapshot[project, path] = (page["id"], page["body_markdown"])
            return snapshot

        before = versions()
        ranks = [hit["path"] for hit in search(opener, base, token, PROJECT, QUERY)]
        report = compare(ranks)
        ordinary = [hit["path"] for hit in search(opener, base, token, PROJECT, ROUTINE_QUERY)]
        sibling_hits = search(opener, base, token, PROJECT, SIBLING_ONLY)
        report.update(ranks=ranks, ordinary=ordinary, sibling_only_hits=len(sibling_hits),
                      seeded_versions_unchanged=before == versions())
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True,
                        help="trusted stock ai-memory executable for a fresh loopback server")
    args = parser.parse_args()
    print(json.dumps(native_smoke(args.binary.resolve(strict=True)), indent=2))


if __name__ == "__main__":
    main()
