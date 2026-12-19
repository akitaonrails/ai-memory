"""Verify checkpoint write permissions and stored attribution on disposable state."""
from argparse import ArgumentParser
import json
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory
from urllib.request import Request

from native_checkpoint_cas import (
    INITIAL, PATH, PROJECT, SIBLING, UNCHANGED, WORKSPACE, McpClient,
    exact, projects, seed_pages, staging_server, tool_payload,
)


WRITER = "fixture-writer"
READER = "fixture-reader"
UPDATED = "# Atlas checkpoint\n\nLatest test still needs review."


def json_request(opener, base, headers, path, *, body=None):
    data = json.dumps(body).encode() if body is not None else None
    with opener.open(Request(base + path, data, headers), timeout=10) as response:
        return json.load(response)


def create_user(opener, base, root_headers, username, level):
    # Use the same public operator endpoints as the native CLI, never a DB edit.
    user = json_request(opener, base, root_headers, "/admin/human-users", body={
        "username": username, "name": username, "email": f"{username}@example.test",
    })["user"]
    require(user.get("username") == username and user.get("role") == "user"
            and bool(user.get("id")), "expected a non-root fixture user")
    credential = json_request(opener, base, root_headers, "/admin/api-credentials", body={
        "username": username, "label": "checkpoint-writer-fixture",
    })
    grant(opener, base, root_headers, username, level)
    token = credential.get("token", "")
    require(token.startswith("aim_"), "expected a newly issued native credential")
    return user["id"], {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}


def grant(opener, base, root_headers, username, level):
    result = json_request(opener, base, root_headers, f"/admin/users/{username}/grant", body={
        "workspace": WORKSPACE, "project": PROJECT, "level": level,
    })
    require(result.get("project") == PROJECT and result.get("level") == level
            and result.get("username") == username and result.get("changed") is True,
            "project grant did not change to the expected level")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_refusal(reply):
    error = reply.get("error") or {}
    message = error.get("message", "")
    # MCP wraps the policy error as JSON-RPC internal_error in this release.
    # A stale, invalid, or generic error is not a permission denial.
    require("result" not in reply and error.get("code") == -32603
            and "you have read access and this needs write" in message.lower(),
            "read-only write did not receive the project permission denial")


def write(client, project_id, expected_id, body):
    return client.call("memory_write_page", workspace=WORKSPACE, project_id=project_id,
                       path=PATH, body=body, expected_page_id=expected_id)


def verify_head(client, project_id, body, expected_id=None):
    page = exact(client, project_id)
    require((expected_id is None or page["page_id"] == expected_id)
            and page["body"].rstrip("\n") == body, "checkpoint version or body mismatch")
    return page["page_id"]


def history(opener, base, headers):
    return json_request(opener, base, headers,
                        f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT}/history/{PATH}")


def verify_history(snapshot, *, previous, current):
    versions = snapshot["versions"]
    require(snapshot.get("total") == len(versions) == 2,
            "expected exactly one accepted revision in page history")
    new, old = versions
    require(old["id"] == previous and old["is_latest"] is False
            and new["id"] == current and new["is_latest"] is True
            and new["supersedes"] == previous
            and (new.get("author") or {}).get("username") == WRITER,
            "page history does not attribute the accepted revision to the writer")


def smoke(binary):
    with TemporaryDirectory(prefix="amh-checkpoint-writer-") as directory:
        root = Path(directory)
        token, pepper = secrets.token_urlsafe(), secrets.token_urlsafe()
        with staging_server(binary, root=root, token=token, token_pepper=pepper,
                            bootstrap_root_password=secrets.token_urlsafe()) as (
            opener, base, _, root_headers
        ):
            seed_pages(opener, base, root_headers, [
                (PROJECT, PATH, "Checkpoint", INITIAL),
                (SIBLING, PATH, "Sibling checkpoint", UNCHANGED),
            ])
            ids = projects(opener, base, root_headers)
            for project in (PROJECT, SIBLING):
                json_request(opener, base, root_headers, "/admin/projects/access", body={
                    "workspace": WORKSPACE, "project": project, "mode": "restricted",
                })
            writer_id, writer_headers = create_user(opener, base, root_headers, WRITER, "write")
            reader_id, reader_headers = create_user(opener, base, root_headers, READER, "read")
            require(writer_id != reader_id and writer_headers != reader_headers,
                    "fixture did not create distinct non-root principals")
            owner = McpClient(base, root_headers, "owner")
            writer = McpClient(base, writer_headers, "writer")
            reader = McpClient(base, reader_headers, "reader")
            target = ids[PROJECT]
            initial = verify_head(owner, target, INITIAL)
            sibling = verify_head(owner, ids[SIBLING], UNCHANGED)
            verify_head(writer, target, INITIAL, initial)
            verify_head(reader, target, INITIAL, initial)
            verify_refusal(write(reader, target, initial, UPDATED))
            verify_head(owner, target, INITIAL, initial)
            accepted = tool_payload(write(writer, target, initial, UPDATED))
            current = accepted["page_id"]
            require(bool(current) and current != initial and accepted.get("path") == PATH,
                    "authorized write did not advance the expected checkpoint version")
            verify_head(reader, target, UPDATED, current)
            grant(opener, base, root_headers, WRITER, "read")
            downgraded = McpClient(base, writer_headers, "writer-now-reader")
            verify_head(downgraded, target, UPDATED, current)
            verify_refusal(write(downgraded, target, current, INITIAL))
            verify_head(owner, target, UPDATED, current)
        with staging_server(binary, root=root, token=token, token_pepper=pepper) as (
            opener, base, _, root_headers
        ):
            require(projects(opener, base, root_headers) == ids, "project IDs changed at restart")
            owner = McpClient(base, root_headers, "owner-after-restart")
            reader = McpClient(base, reader_headers, "reader-after-restart")
            verify_head(reader, target, UPDATED, current)
            verify_head(owner, ids[SIBLING], UNCHANGED, sibling)
            verify_history(history(opener, base, reader_headers),
                           previous=initial, current=current)
    return {"principals": 2, "authorized_versions": 1, "permission_denials": 2,
            "cold_checkpoint_matches": True, "stored_author_matches": True,
            "sibling_unchanged": True, "task_test_publisher_attested": False}


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    print(json.dumps(smoke(parser.parse_args().binary.resolve(strict=True)), indent=2))
