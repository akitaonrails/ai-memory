"""End-to-end checks against a real ai-memory server.

Skipped unless AI_MEMORY_BIN points at an ai-memory binary. Validates that the
plugin's three wire contracts (capture, briefing, search) match a live server,
the gap unit tests with a mock transport cannot close.
"""

import os
import socket
import subprocess
import time

import httpx
import pytest

from ai_memory_hermes.client import AiMemoryClient

BIN = os.environ.get("AI_MEMORY_BIN")
pytestmark = pytest.mark.integration

if not BIN:
    pytest.skip("AI_MEMORY_BIN not set", allow_module_level=True)

assert BIN  # narrow for the subprocess calls below; the skip guarantees it


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@pytest.fixture(scope="module")
def server(tmp_path_factory):
    data_dir = tmp_path_factory.mktemp("ai-memory-data")
    port = _free_port()
    env = {
        **os.environ,
        "AI_MEMORY_DATA_DIR": str(data_dir),
        "AI_MEMORY_AUTH_TOKEN": "integration-token",
    }
    subprocess.run([BIN, "init"], env=env, check=True, capture_output=True)
    proc = subprocess.Popen(
        [BIN, "serve", "--transport", "http", "--bind", f"127.0.0.1:{port}", "--enable-api"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"
    try:
        for _ in range(120):
            try:
                if httpx.get(f"{base}/healthz", timeout=1).status_code == 200:
                    break
            except httpx.HTTPError:
                pass
            time.sleep(0.5)
        else:
            raise RuntimeError("server did not become ready")
        yield base
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()


@pytest.fixture
def client(server):
    with AiMemoryClient(
        server,
        token="integration-token",
        workspace="default",
        project="scratch",
    ) as c:
        yield c


def test_capture_and_briefing_roundtrip(client):
    assert client.capture("session-start", session_id="s-int", body={"cwd": "/work/scratch"})
    assert client.capture(
        "user-prompt", session_id="s-int", body={"prompt": "the deploy token lives in Vault"}
    )
    # Capture is fire-and-forget (HTTP 202); the server ingests asynchronously,
    # so poll the brief until both observations land rather than racing it.
    brief = {}
    for _ in range(40):
        brief = client.briefing()
        if brief.get("counts", {}).get("observations", 0) >= 2:
            break
        time.sleep(0.25)
    assert isinstance(brief, dict)
    assert "pending_handoff_count" in brief
    assert brief.get("counts", {}).get("observations", 0) >= 2


def test_search_returns_a_list(client):
    # Empty-but-valid is the honest contract for an unconsolidated corpus.
    assert isinstance(client.search("deploy token"), list)
