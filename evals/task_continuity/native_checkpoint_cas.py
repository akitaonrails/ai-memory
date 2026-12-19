"""Normal MCP CAS contention and cold-read smoke, using a disposable loopback server."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory
from threading import Barrier
from urllib.request import ProxyHandler, Request, build_opener

from native_restart import seed_pages, staging_server
from benchmark import NoRedirect


WORKSPACE = "default"
PROJECT = "atlas-cas"
SIBLING = "atlas-sibling"
PATH = "notes/atlas-checkpoint.md"
INITIAL = "# Atlas checkpoint\n\nInitial revision."
UNCHANGED = "# Atlas checkpoint\n\nSibling unaffected."
PROPOSALS = {
    "a": "# Atlas checkpoint\n\nClient A observed a failed test.",
    "b": "# Atlas checkpoint\n\nClient B observed a passed test.",
}


class McpClient:
    """One stateless or negotiated HTTP connection context per test client."""

    def __init__(self, base, headers, name):
        self.url = base + "/mcp"
        self.opener = build_opener(ProxyHandler({}), NoRedirect())
        self.headers = dict(headers, Accept="application/json, text/event-stream")
        self.request_id = 0
        init = self.request("initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": name, "version": "1"},
        })
        self.headers["MCP-Protocol-Version"] = init["result"]["protocolVersion"]
        self.request("notifications/initialized", {}, notification=True)

    def request(self, method, params, *, notification=False):
        data = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            self.request_id += 1
            data["id"] = self.request_id
        request = Request(self.url, json.dumps(data).encode(), self.headers)
        with self.opener.open(request, timeout=10) as response:
            session = response.headers.get("Mcp-Session-Id")
            if session:
                self.headers["Mcp-Session-Id"] = session
            if notification:
                return None
            payload = read_message(response, data["id"])
        if payload.get("id") != data["id"]:
            raise ValueError("MCP response did not match the request ID")
        return payload

    def call(self, name, **arguments):
        return self.request("tools/call", {"name": name, "arguments": arguments})


def read_message(response, request_id):
    if response.headers.get_content_type() != "text/event-stream":
        return json.load(response)
    # End each SSE frame at its blank line; ignore notifications and comments.
    chunks = []
    for line in response:
        line = line.decode().rstrip("\r\n")
        if not line and chunks:
            value = json.loads("\n".join(chunks))
            if value.get("id") == request_id:
                return value
            chunks = []
        elif line.startswith("data:"):
            chunks.append(line[5:].lstrip(" "))
    raise ValueError("MCP event stream ended without the expected reply")


def tool_payload(envelope):
    result = envelope.get("result") or {}
    if "error" in envelope or result.get("isError"):
        raise ValueError("MCP tool did not return a success payload")
    return json.loads(result["content"][0]["text"])


def exact(client, project_id):
    page = tool_payload(client.call("memory_read_page", workspace=WORKSPACE,
                                   project_id=project_id, path=PATH))
    if (page["path"] != PATH or not page.get("page_id") or page.get("truncated")
            or page.get("expired") or page.get("served_from") == "db-fallback"):
        raise ValueError("exact read did not return a complete indexed wiki version")
    return page


def projects(opener, base, headers):
    with opener.open(Request(base + "/api/v1/projects?workspace=default",
                             headers=headers), timeout=10) as response:
        rows = json.load(response)
    ids = {}
    for name in (PROJECT, SIBLING):
        [project] = [row for row in rows if row["workspace_name"] == WORKSPACE
                     and row["project_name"] == name]
        ids[name] = project["project_id"]
    if ids[PROJECT] == ids[SIBLING]:
        raise ValueError("fixture projects have the same identity")
    return ids


def verify_cas(initial_id, contenders):
    accepted = [x for x in contenders if "error" not in x["reply"]]
    rejected = [x for x in contenders if "error" in x["reply"]]
    if (len(contenders) != 2 or len({x["client"] for x in contenders}) != 2
            or any(x["observed_id"] != initial_id for x in contenders)
            or len(accepted) != 1 or len(rejected) != 1):
        raise ValueError("expected exactly one winner from two readers of the same version")
    artifact = tool_payload(accepted[0]["reply"])
    winner_id = artifact["page_id"]
    if artifact["path"] != PATH or not winner_id or winner_id == initial_id:
        raise ValueError("winner did not return an advanced version of the same path")
    error = rejected[0]["reply"]["error"]
    if error.get("code") != -32600 or error.get("data") != {
        "reason": "precondition_failed", "path": PATH,
        "expected_page_id": initial_id, "current_page_id": winner_id,
    }:
        raise ValueError("loser did not receive the documented stale-version error")
    return accepted[0]["client"], winner_id


def contender(base, headers, project_id, name, rendezvous):
    client = McpClient(base, headers, name)
    old = exact(client, project_id)
    if old["body"].rstrip("\n") != INITIAL:
        raise ValueError("client did not read the initial body")
    rendezvous.wait(timeout=15)
    reply = client.call("memory_write_page", workspace=WORKSPACE, project_id=project_id,
                        path=PATH, body=PROPOSALS[name], expected_page_id=old["page_id"])
    return {"client": name, "observed_id": old["page_id"], "proposal": PROPOSALS[name],
            "reply": reply}


def smoke(binary):
    token = secrets.token_urlsafe()
    with TemporaryDirectory(prefix="amh-checkpoint-cas-") as directory:
        root = Path(directory)
        with staging_server(binary, root=root, token=token) as (op, base, _, headers):
            seed_pages(op, base, headers, [(PROJECT, PATH, "Atlas", INITIAL),
                                           (SIBLING, PATH, "Atlas sibling", UNCHANGED)])
            ids = projects(op, base, headers)
            reader = McpClient(base, headers, "before")
            initial = exact(reader, ids[PROJECT])
            sibling = exact(reader, ids[SIBLING])
            rendezvous = Barrier(2)
            with ThreadPoolExecutor(max_workers=2) as pool:
                futures = [pool.submit(contender, base, headers, ids[PROJECT],
                                       name, rendezvous) for name in PROPOSALS]
                contenders = [future.result() for future in futures]
            winner, winner_id = verify_cas(initial["page_id"], contenders)
        with staging_server(binary, root=root, token=token) as (op, base, _, headers):
            if projects(op, base, headers) != ids:
                raise ValueError("project identity changed after restart")
            reader = McpClient(base, headers, "after")
            restored = exact(reader, ids[PROJECT])
            neighbor = exact(reader, ids[SIBLING])
            if restored["page_id"] != winner_id or restored["body"].rstrip("\n") != PROPOSALS[winner]:
                raise ValueError("cold exact read did not return the accepted version and body")
            if (neighbor["page_id"] != sibling["page_id"]
                    or neighbor["body"].rstrip("\n") != UNCHANGED):
                raise ValueError("same-path sibling changed")
    return {"initial_id": initial["page_id"], "winner": winner, "winner_id": winner_id,
            "contenders": contenders, "cold_version_matches": True, "sibling_unchanged": True}


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    print(json.dumps(smoke(parser.parse_args().binary.resolve(strict=True)), indent=2))
