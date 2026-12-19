"""Paired stock lexical smoke on frozen synthetic data, never a release gate."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import re
import subprocess
import sys
import tempfile
from urllib.error import HTTPError

DRIVER = Path(__file__).resolve().parents[1] / "scoped_retrieval"
sys.path.insert(0, str(DRIVER))
from benchmark import benchmark, endpoint, request_hits, score
from lexical_compare import FROZEN, validate
from smoke import seed_pages, staging_server

BUILD_FIELDS = ("rustc_verbose", "target", "profile", "features", "build_command")


def digest(path):
    with path.open("rb") as stream:
        h = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], check=True,
                          capture_output=True, text=True, timeout=30).stdout.strip()


def inspect_arm(binary, repo, manifest, label):
    m = json.loads(manifest.read_text(encoding="utf-8"))
    if not isinstance(m, dict):
        raise ValueError(f"{label}: manifest must be a JSON object")
    for key in ("commit", "tree", "binary_sha256", "cargo_lock_sha256",
                "version", *BUILD_FIELDS):
        if not isinstance(m.get(key), str) or not m[key].strip():
            raise ValueError(f"{label}: manifest requires nonempty {key}")
    if not re.fullmatch("[0-9a-f]{40}", m["commit"]):
        raise ValueError(f"{label}: use a full Git commit pin")
    if repo.resolve() != Path(git(repo, "rev-parse", "--show-toplevel")).resolve():
        raise ValueError(f"{label}: supply the repository root, not a subdirectory")
    if git(repo, "status", "--porcelain", "--untracked-files=normal"):
        raise ValueError(f"{label}: source checkout is not clean")
    checks = {"commit": git(repo, "rev-parse", "HEAD"),
              "tree": git(repo, "rev-parse", "HEAD^{tree}"),
              "cargo_lock_sha256": digest(repo / "Cargo.lock"),
              "binary_sha256": digest(binary)}
    for key, value in checks.items():
        if m[key] != value:
            raise ValueError(f"{label}: manifest {key} does not match")
    with isolated_process_context():
        actual = subprocess.run([str(binary), "--version"], check=True,
                                capture_output=True, timeout=10, text=True).stdout.strip()
    if actual != m["version"]:
        raise ValueError(f"{label}: manifest version does not match executable")
    return {key: m[key] for key in ("version", *checks, *BUILD_FIELDS)}


def compare_inputs(old, new, control):
    for key in BUILD_FIELDS:
        if old[key] != new[key]:
            raise ValueError(f"incomparable builds: {key} differs")
    equal = [key for key in ("commit", "tree", "binary_sha256", "cargo_lock_sha256", "version")
             if old[key] == new[key]]
    if control and len(equal) != 5:
        raise ValueError("same-binary control requires identical pins, lock, bytes and version")
    if not control and any(key in equal for key in ("commit", "tree", "binary_sha256")):
        raise ValueError("comparison requires distinct commit, tree and executable bytes")


@contextmanager
def isolated_process_context():
    # Single-threaded CLI only: replace process-wide env/cwd while operating a fixture.
    env, cwd = dict(os.environ), Path.cwd()
    with tempfile.TemporaryDirectory(prefix="ai-memory-paired-") as temp:
        try:
            os.chdir(temp)
            os.environ.clear()
            os.environ.update(PATH=os.defpath, LANG="C.UTF-8", HOME=temp, TMPDIR=temp)
            yield
        finally:
            os.environ.clear()
            os.environ.update(env)
            os.chdir(cwd)


def paired_orders(seeds):
    orders = []
    start = random.Random(seeds[0]).randrange(2)
    for i, seed in enumerate(seeds):
        arms = ["old", "new"]
        if (i + start) % 2:
            arms.reverse()
        orders.append((seed, arms))
    return orders


def one_arm(binary, data, cases, repeats):
    pages = [(data["project"], *row) for row in data["pages"]]
    pages.extend(("retrieval-sibling", *row) for row in data["sibling_pages"])
    first, timing = {}, []
    with isolated_process_context(), staging_server(binary) as (opener, base, token, headers):
        seed_pages(opener, base, headers, pages)

        def search(case):
            hits, elapsed = request_hits(opener, endpoint(base + "/api/v1"), token, case)
            initial = case["id"] not in first
            if initial:
                first[case["id"]] = score(case, hits)
            timing.append({"case": case["id"], "initial": initial, "ms": elapsed})
            return hits, elapsed

        summary = benchmark(cases, search, repeats)
    return {"summary": summary, "first_request_quality": first, "timing": timing}


def host():
    result = {"os": platform.system(), "kernel": platform.release(),
              "machine": platform.machine(), "python": platform.python_version(),
              "logical_cpus": os.cpu_count()}
    if hasattr(os, "sched_getaffinity"):
        result["available_cpus"] = len(os.sched_getaffinity(0))
    meminfo, cpuinfo = Path("/proc/meminfo"), Path("/proc/cpuinfo")
    if meminfo.is_file():
        result["ram"] = meminfo.read_text().splitlines()[0].split(":", 1)[1].strip()
    if cpuinfo.is_file():
        result["cpu_model"] = next((row.split(":", 1)[1].strip()
                                    for row in cpuinfo.read_text().splitlines()
                                    if row.startswith("model name")), None)
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for arm in ("old", "new"):
        for name in ("binary", "repo", "manifest"):
            parser.add_argument(f"--{arm}-{name}", required=True, type=Path)
    parser.add_argument("--seeds", type=int, nargs="+", default=[1729, 8675309, 20261218])
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--same-binary-control", action="store_true")
    args = parser.parse_args(argv)
    if not 1 <= args.repeats <= 100 or len(args.seeds) != len(set(args.seeds)):
        parser.error("repeats must be 1..100 and seeds must be distinct")
    try:
        binaries = {arm: getattr(args, f"{arm}_binary").resolve(strict=True)
                    for arm in ("old", "new")}
        metadata = {arm: inspect_arm(binaries[arm], getattr(args, f"{arm}_repo"),
                                     getattr(args, f"{arm}_manifest"), arm)
                    for arm in binaries}
        compare_inputs(metadata["old"], metadata["new"], args.same_binary_control)
        if not args.same_binary_control:
            try:
                git(args.new_repo, "merge-base", "--is-ancestor", metadata["old"]["commit"],
                    metadata["new"]["commit"])
            except subprocess.CalledProcessError:
                raise ValueError("old pin must be an ancestor available in the new checkout") from None
        raw = FROZEN.read_bytes()
        data = json.loads(raw)
        cases = validate(data)
        report = {
            "mode": "same-binary control" if args.same_binary_control else "paired stock",
            "release_evidence": False,
            "controls": "Sequential; isolated profiles/DB; OS cache uncontrolled; untimed seed/readiness",
            "host": host(), "arms": metadata,
            "fixture_sha256": hashlib.sha256(raw).hexdigest(),
            "driver_sha256": {p.name: digest(p) for p in
                              (Path(__file__), DRIVER / "benchmark.py", DRIVER / "smoke.py",
                               DRIVER / "lexical_compare.py")},
            "unique_quality_cases": len(cases),
            "positive_quality_cases": sum(not case["expected_empty"] for case in cases),
            "timing_requests_per_arm_total": len(cases) * (args.repeats + 1) * len(args.seeds),
            "pairs": [],
        }
        for seed, arms in paired_orders(args.seeds):
            shuffled = cases.copy()
            random.Random(seed).shuffle(shuffled)
            pair = {"seed": seed, "arm_order": arms, "case_order": [c["id"] for c in shuffled],
                    "results": {}}
            for arm in arms:
                try:
                    pair["results"][arm] = one_arm(binaries[arm], data, shuffled, args.repeats)
                except (OSError, HTTPError, ValueError, subprocess.SubprocessError) as exc:
                    detail = f"HTTP {exc.code}" if isinstance(exc, HTTPError) else str(exc)
                    raise ValueError(f"{arm}, seed {seed}: {detail}") from None
            report["pairs"].append(pair)
        print(json.dumps(report, indent=2))
        return 0
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f"paired starter failed: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
