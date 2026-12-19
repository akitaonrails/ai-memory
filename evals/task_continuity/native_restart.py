"""Loopback development smoke for long-task continuation on unmodified stock."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import secrets
import sys
import tempfile
from urllib.error import HTTPError
from urllib.request import Request


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scoped_retrieval"))
from benchmark import endpoint, request_hits, score
from smoke import seed_pages, staging_server


HEAD = "notes/current.md"
HISTORY = "notes/historical.md"
ROUTINE = "notes/compiler.md"
QUERY = "atlas regression release resume deployment"
BUDGET = 1024
SCENARIOS = {
    "failed-after-pass": ("failed", "fix regression"),
    "passed-after-fail": ("passed", "prepare review"),
    "missing-head": None,
}


def checkpoint(status, action):
    return f"status: {status}\nnext: {action}"


def resolve(opener, base, headers, project, path):
    if path is None:
        return None
    url = f"{base}/api/v1/workspaces/default/projects/{project}/pages/{path}"
    try:
        with opener.open(Request(url, headers=headers), timeout=10) as response:
            page = json.load(response)
    except HTTPError as exc:
        if exc.code == 404:
            return None
        raise
    if page["path"] != path or page["project"] != project:
        raise ValueError("unexpected page identity")
    return page


def context(page):
    if page is None:
        return None
    record = {"path": page["path"], "text": page["body_markdown"]}
    wire = json.dumps(record, ensure_ascii=False, separators=(",", ":")).encode()
    if len(wire) > BUDGET:
        return None
    return record


def search(opener, base, token, project, query):
    case = dict(id=project, workspace="default", project=project, query=query)
    hits, _ = request_hits(opener, endpoint(base + "/api/v1"), token, case)
    score(dict(case, expected_empty=True), hits)
    return hits


def result(record):
    if record is None:
        return None
    status = next((line.removeprefix("status: ") for line in record["text"].splitlines()
                   if line.startswith("status: ")), None)
    action = next((line.removeprefix("next: ") for line in record["text"].splitlines()
                   if line.startswith("next: ")), None)
    return [status, action] if status in {"failed", "passed"} and action else None


def smoke(binary):
    with tempfile.TemporaryDirectory(prefix="amh-continuity-") as data:
        root = Path(data)
        token = secrets.token_urlsafe()
        with staging_server(binary, root=root, token=token) as (opener, base, token, headers):
            seed = []
            for project, desired in SCENARIOS.items():
                old = ("failed", "fix regression") if project == "passed-after-fail" else ("passed", "prepare review")
                seed.extend([
                    (project, HISTORY, QUERY, QUERY + "\n" + checkpoint(*old)),
                    (project, ROUTINE, "tungsten compiler warning", "tungsten compiler warning details"),
                ])
                if desired is not None:
                    seed.append((project, HEAD, "Current task state", QUERY + "\n" + checkpoint(*old)))
            seed.extend([("sibling", HEAD, QUERY, checkpoint("passed", "wrong project")),
                         ("sibling", HISTORY, QUERY, "siblingonlyzebra")])
            seed_pages(opener, base, headers, seed)
            old_heads = {}
            for project, desired in SCENARIOS.items():
                if desired is not None:
                    old_heads[project] = resolve(opener, base, headers, project, HEAD)["id"]
                    seed_pages(opener, base, headers, [(project, HEAD, "Current task state", QUERY + "\n" + checkpoint(*desired))])
        results = {}
        with staging_server(binary, root=root, token=token) as (opener, base, token, headers):
            for project, desired in SCENARIOS.items():
                head = resolve(opener, base, headers, project, HEAD)
                if desired is not None and (head is None or head["id"] == old_heads[project]):
                    raise ValueError("new page version did not persist through restart")
                hits = search(opener, base, token, project, QUERY)
                top5 = [resolve(opener, base, headers, project, hit["path"]) for hit in hits[:5]]
                latest = sorted(
                    ((datetime.fromisoformat(page["updated_at"].replace("Z", "+00:00")), outcome)
                     for page in top5 if (outcome := result(context(page))) is not None),
                    key=lambda entry: entry[0], reverse=True,
                )
                # Ambiguous timestamps are not evidence of which result is current.
                newest = latest[0][1] if latest and (
                    len(latest) == 1 or latest[0][0] > latest[1][0]
                ) else None
                ordinary = search(opener, base, token, project, "tungsten compiler warning")
                sibling = search(opener, base, token, project, "siblingonlyzebra")
                results[project] = {
                    "ranks": [hit["path"] for hit in hits],
                    "stock_top1": result(context(top5[0])) if top5 else None,
                    "newest_stock_top5": newest,
                    "checkpoint_only": result(context(head)),
                    "expected": None if desired is None else list(desired),
                    "ordinary_top1": ordinary[0]["path"] if ordinary else None,
                    "sibling_only_hits": len(sibling),
                }
    return {"context_budget_bytes": BUDGET, "cases": results}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(smoke(args.binary.resolve(strict=True)), indent=2))


if __name__ == "__main__":
    main()
