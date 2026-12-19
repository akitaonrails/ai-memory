#!/usr/bin/env python3
"""Run the scoped baseline against a supplied local ai-memory executable."""
import argparse
from contextlib import contextmanager, nullcontext
from functools import partial
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener

from benchmark import NoRedirect, benchmark, endpoint, read_cases, request_hits


PAGES = (
    ("retrieval-baseline", "decisions/queue.md", "Retry queue", "Hàng đợi đồng bộ sử dụng idempotency keys."),
    ("retrieval-baseline", "failures/fts.md", "FTS failure", "BM25 benchmark fixtures must contain indexed text."),
    ("retrieval-sibling", "decisions/queue.md", "Sibling queue", "idempotency BM25 siblingonlyguardzebra"),
)


@contextmanager
def staging_server(binary, *, root=None, token=None, token_pepper=None,
                   bootstrap_root_password=None):
    env = {
        k: v for k, v in os.environ.items()
        if not k.upper().startswith("AI_MEMORY_")
        and k.upper() not in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "LLM_API_KEY")
    }
    token = token or secrets.token_urlsafe()
    env.update(AI_MEMORY_AUTH_TOKEN=token, AI_MEMORY_EMBEDDING_PROVIDER="none")
    if token_pepper is not None:
        env["AI_MEMORY_AUTH__TOKEN_PEPPER"] = token_pepper
    if bootstrap_root_password is not None:
        env["AI_MEMORY_AUTH__INITIAL_ROOT_PASSWORD"] = bootstrap_root_password
    opener = build_opener(ProxyHandler({}), NoRedirect())
    headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}
    profile = (tempfile.TemporaryDirectory(prefix="ai-memory-scoped-eval-")
               if root is None else nullcontext(root))
    with profile as data:
        root = Path(data)
        home = root / "home"
        home.mkdir(exist_ok=True)
        env.update(
            HOME=str(home), USERPROFILE=str(home),
            XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"),
            XDG_CACHE_HOME=str(home / "cache"), XDG_STATE_HOME=str(home / "state"),
            APPDATA=str(home / "appdata"), LOCALAPPDATA=str(home / "localappdata"),
            GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
        )
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        api = base + "/api/v1"
        with tempfile.TemporaryFile(mode="w+b") as log:
            with subprocess.Popen(
                [str(binary), "serve", "--transport", "http", "--enable-api",
                 "--bind", f"127.0.0.1:{port}", "--data-dir", str(root / "memory")],
                env=env, stdout=log, stderr=log,
            ) as process:
                try:
                    wait_ready(opener, api, headers, process)
                    yield opener, base, token, headers
                finally:
                    if process.poll() is None:
                        process.terminate()
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()


def seed_pages(opener, base, headers, pages):
    for project, path, title, body in pages:
        payload = json.dumps(
            {"workspace": "default", "project": project, "path": path,
             "title": title, "body": body,
             "kind": "decision" if path.startswith("decisions/") else "gotcha"}
        ).encode()
        req = Request(base + "/admin/write-page", data=payload, headers=headers)
        with opener.open(req, timeout=10) as response:
            response.read()


def smoke(binary, repeats):
    with staging_server(binary) as (opener, base, token, headers):
        seed_pages(opener, base, headers, PAGES)
        api = base + "/api/v1"
        cases = read_cases(Path(__file__).with_name("cases.json"))
        result = benchmark(cases, partial(request_hits, opener, endpoint(api), token), repeats)
        if result["mean_recall_at_5"] != 1.0 or result["first_request_duplicate_hits"]:
            raise ValueError("smoke corpus recall or uniqueness check failed")
        if result["negative_false_positive_rate"] != 0.0:
            raise ValueError("sibling-only query returned a hit in the target project")
        briefing = api + "/workspaces/default/projects/retrieval-baseline/briefing"
        check_briefing(opener, briefing, headers)
        result["settled_briefing"] = "passed"
        return result


def check_briefing(opener, url, headers):
    for suffix, opt_in in (("", False), ("?settled_first=false", False), ("?settled_first=true", True)):
        with opener.open(Request(url + suffix, headers=headers), timeout=10) as response:
            if response.headers.get("Cache-Control") != "private, no-store":
                raise ValueError("briefing response missing private, no-store")
            snapshot = json.load(response)
        if opt_in:
            if [row["path"] for row in snapshot.get("settled", [])] != ["decisions/queue.md"]:
                raise ValueError("settled briefing omitted the decision or returned a foreign page")
        elif "settled" in snapshot:
            raise ValueError("settled briefing was not opt-in")


def wait_ready(opener, api, headers, process):
    until = time.monotonic() + 30
    while time.monotonic() < until and process.poll() is None:
        try:
            with opener.open(Request(api + "/workspaces", headers=headers), timeout=1):
                return
        except HTTPError as exc:
            raise ValueError(f"server readiness request failed with HTTP {exc.code}") from None
        except URLError:
            time.sleep(0.1)
    raise ValueError("staging server did not open its authenticated API within 30 seconds")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=20)
    args = parser.parse_args()
    if not 1 <= args.repeats <= 100:
        parser.error("--repeats must be between 1 and 100")
    try:
        result = smoke(args.binary.resolve(strict=True), args.repeats)
    except HTTPError as exc:
        sys.exit(f"smoke failed: HTTP {exc.code}")
    except (OSError, ValueError) as exc:
        sys.exit(f"smoke failed: {exc}")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
