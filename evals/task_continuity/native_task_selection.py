"""Synthetic eval: three policies on native results across a real restart."""
from argparse import ArgumentParser
from datetime import datetime
import json
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory
from time import sleep

from native_restart import HEAD, QUERY, ROUTINE, context, checkpoint, resolve
from native_restart import search, seed_pages, staging_server, result


def fields(page, key):
    prefix = key + ": "
    return [line[len(prefix):] for line in page["body_markdown"].splitlines()
            if line.startswith(prefix)]


def arm(pages):
    valid = [(page, result(context(page))) for page in pages]
    valid = [(page, value) for page, value in valid if value is not None]
    latest = sorted(((datetime.fromisoformat(p["updated_at"]), value)
                     for p, value in valid), key=lambda item: item[0], reverse=True)
    decision = (latest[0][1] if latest and
                (len(latest) == 1 or latest[0][0] > latest[1][0]) else None)
    return dict(evidence=bool(valid), decision=decision)


def compare(top5, head, task, build, expected_id):
    def matches(page):
        return fields(page, "task") == [task] and fields(page, "build") == [build]

    exact = [head] if (expected_id is not None and head is not None
                       and head["id"] == expected_id and matches(head)) else []
    return dict(freshness=arm(top5), task_build=arm([p for p in top5 if matches(p)]),
                exact=arm(exact), historical_task_evidence=any(
                    fields(p, "task") == [task] for p in top5))


SCENARIOS = ("wrong-task", "wrong-build", "missing", "missing-same-build", "outside-top5")


def observation(task, build, status, action):
    return f"task: {task}\nbuild: {build}\n{checkpoint(status, action)}"


def smoke(binary):
    with TemporaryDirectory(prefix="amh-task-selection-") as directory:
        root, token = Path(directory), secrets.token_urlsafe()
        ids = {}
        with staging_server(binary, root=root, token=token) as (op, base, _, headers):
            for project in SCENARIOS:
                rows = [(project, ROUTINE, "tungsten compiler warning", "tungsten compiler warning"),
                        (project, "notes/previous.md", QUERY,
                         QUERY + "\n" + observation("a", "one" if project == "missing-same-build" else "old",
                                     "passed", "review old A"))]
                if not project.startswith("missing"):
                    title = "Current evidence" if project == "outside-top5" else QUERY
                    rows.append((project, HEAD, title, QUERY + "\n" +
                                 observation("a", "old", "passed", "review old A")))
                seed_pages(op, base, headers, rows)
                if not project.startswith("missing"):
                    old_id = resolve(op, base, headers, project, HEAD)["id"]
                    build = "old" if project == "wrong-build" else "one"
                    seed_pages(op, base, headers, [(project, HEAD, title, QUERY + "\n" +
                               observation("a", build, "failed", "fix A"))])
                    ids[project] = resolve(op, base, headers, project, HEAD)["id"]
                    if ids[project] == old_id:
                        raise ValueError("update did not advance checkpoint version")
                sleep(.03)
                count = 6 if project == "outside-top5" else 1
                seed_pages(op, base, headers, [
                    (project, f"notes/b-{i}.md", QUERY,
                     QUERY + "\n" + observation("b", "one", "passed", "review B"))
                    for i in range(count)
                ])
        output = {}
        with staging_server(binary, root=root, token=token) as (op, base, _, headers):
            for project in SCENARIOS:
                paths = [hit["path"] for hit in search(op, base, token, project, QUERY)]
                pages = [resolve(op, base, headers, project, path) for path in paths[:5]]
                if any(page is None for page in pages):
                    raise ValueError("ranked fixture page disappeared after restart")
                head = resolve(op, base, headers, project, HEAD)
                if (head["id"] if head else None) != ids.get(project):
                    raise ValueError("fixture checkpoint version changed across restart")
                ordinary = search(op, base, token, project, "tungsten compiler warning")
                output[project] = dict(
                    compare(pages, head, "a", "one", ids.get(project)), ranks=paths,
                    top5=paths[:5], ordinary=ordinary[0]["path"] if ordinary else None,
                    search_reads=1 + len(pages), exact_reads=1,
                    search_page_body_bytes=sum(len(p["body_markdown"].encode()) for p in pages),
                    exact_page_body_bytes=len(head["body_markdown"].encode()) if head else 0,
                )
        return output


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    print(json.dumps(smoke(parser.parse_args().binary.resolve(strict=True)), indent=2))
