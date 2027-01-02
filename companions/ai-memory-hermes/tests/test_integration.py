"""End-to-end checks against a real ai-memory server.

Skipped unless AI_MEMORY_BIN points at an ai-memory binary. Validates that the
plugin's three wire contracts (capture, briefing, search) match a live server,
the gap unit tests with a mock transport cannot close.
"""

import json
import os
import shlex
import socket
import subprocess
import time

import httpx
import pytest

from ai_memory_hermes.client import AiMemoryClient
from ai_memory_hermes.provider import AiMemoryProvider
from ai_memory_hermes.scope import resolve_scope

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


def eventually(read, wanted):
    """Capture is ingested after the 202, so poll until it shows."""
    for _ in range(40):
        value = read()
        if wanted(value):
            return value
        time.sleep(0.25)
    raise AssertionError(f"never became true; last value: {value}")


def checkout(path, remote):
    path.mkdir(parents=True)
    for args in (["init", "-q"], ["remote", "add", "origin", remote]):
        subprocess.run(["git", *args], cwd=path, check=True)
    return path


def names(client, workspace="default"):
    return {row["project_name"]: row["project_id"] for row in client.projects(workspace)}


def old_build_session(server, cwd, project):
    """What a build that named projects after the folder stored for ``cwd``."""
    with AiMemoryClient(server, token="integration-token", project=project) as old:
        session = f"old-{project}"
        assert old.capture("session-start", session_id=session, body={"cwd": str(cwd)})
        # Events are ingested concurrently; the first one stored sets the session's cwd.
        eventually(lambda: old.has_hermes_sessions("default", project, str(cwd)), bool)
        assert old.capture("user-prompt", session_id=session, body={"prompt": "from before"})
        assert old.capture("session-end", session_id=session)
        eventually(
            lambda: next(p for p in old.projects("default") if p["project_name"] == project),
            lambda row: row["open_session_count"] == 0 and row["observation_count"] >= 3,
        )


def start_session(server, monkeypatch, cwd):
    """A new session in ``cwd``; returns its provider and the notices it raised."""
    monkeypatch.setenv("AI_MEMORY_SERVER_URL", server)
    monkeypatch.setenv("AI_MEMORY_AUTH_TOKEN", "integration-token")
    notices = []
    provider = AiMemoryProvider()
    provider.initialize(f"new-{cwd.name}", cwd=str(cwd), warning_callback=notices.append)
    return provider, notices


def test_switched_session_keeps_its_directory_with_an_explicit_project(
    server, tmp_path, monkeypatch
):
    repo = checkout(tmp_path / "switch", "git@github.com:acme/switch.git")
    (repo / ".ai-memory.toml").write_text('project = "marked"\n')
    monkeypatch.setenv("AI_MEMORY_PROJECT", "pinned")
    provider, _ = start_session(server, monkeypatch, repo)
    try:
        provider.on_session_switch("switched", reset=True)
        provider.sync_turn("in the new session", "reply")

        eventually(provider._client.briefing, lambda b: b.get("counts", {}).get("sessions") == 2)
        rows = httpx.get(
            f"{server}/api/v1/workspaces/default/projects/pinned/sessions",
            headers={"authorization": "Bearer integration-token"},
            params={"include_open": "true"},
        ).json()["sessions"]
        assert [row["cwd"] for row in rows] == [str(repo), str(repo)]
    finally:
        provider.shutdown()


def test_briefing_reads_the_folder_project_when_the_server_ignores_the_remote(
    server, tmp_path, monkeypatch
):
    repo = checkout(tmp_path / "wiki", "git@git.test:acme/my repo.git")
    provider, _ = start_session(server, monkeypatch, repo)
    try:
        eventually(provider._client.briefing, lambda b: b.get("counts", {}).get("sessions") == 1)
    finally:
        provider.shutdown()


def test_briefing_reads_a_project_named_with_a_vowel_sign(server, client, tmp_path, monkeypatch):
    # #3340: the server keeps U+093E in the name; the plugin must read it there.
    repo = checkout(tmp_path / "notes", "git@lab.test:org/\u092d\u093e\u0930\u0924.git")
    provider, _ = start_session(server, monkeypatch, repo)
    try:
        eventually(lambda: names(client), lambda found: "org-\u092d\u093e\u0930\u0924" in found)
        assert provider._client.project == "org-\u092d\u093e\u0930\u0924"
        eventually(provider._client.briefing, lambda b: b.get("counts", {}).get("sessions") == 1)
    finally:
        provider.shutdown()


def test_the_server_renames_an_old_folder_project_in_place(server, client, tmp_path, monkeypatch):
    repo = checkout(tmp_path / "inplace", "git@github.com:acme/inplace.git")
    old_build_session(server, repo, "inplace")
    old_id = names(client)["inplace"]
    provider, notices = start_session(server, monkeypatch, repo)
    found = eventually(lambda: names(client), lambda found: "acme-inplace" in found)
    assert found["acme-inplace"] == old_id
    assert "inplace" not in found
    counts = eventually(
        lambda: provider._client.briefing()["counts"], lambda counts: counts["sessions"] == 2
    )
    assert counts["observations"] >= 3
    provider.shutdown()
    assert notices == []


@pytest.mark.parametrize(
    ("workspace", "project", "steps"),
    [
        ("default", "shared", 1),
        ("team", "split-team", 3),
        ("occupied", "shared", 3),
        ("alias", "shared", 3),
        ("moved", "-shared project", 2),
    ],
)
def test_the_printed_commands_repair_a_split(
    server, client, tmp_path, monkeypatch, workspace, project, steps
):
    name = f"split-{workspace}"
    repo = checkout(tmp_path / name, f"https://github.com/acme/{name}")
    old_build_session(server, repo, name)
    if workspace in ("occupied", "alias"):
        # A different repository can own the old name as a Git alias even
        # though /projects lists only the path-based name.
        stored = name
        params = {"workspace": workspace, "project": name}
        if workspace == "alias":
            stored = f"other-{name}"
            params = {
                "workspace": workspace,
                "identity": f"github.com/other/{name}",
                "identity_src": "git_remote",
                "identity_style": "path",
            }
        with AiMemoryClient(
            server, token="integration-token", capture_params=params
        ) as other:
            assert other.capture(
                "session-start", session_id=f"unrelated-{workspace}", body={"cwd": "/other"}
            )
            listed = eventually(lambda: names(client, workspace), lambda found: stored in found)
            if workspace == "alias":
                assert name not in listed
            unrelated_id = listed[stored]
            assert client.has_hermes_sessions(workspace, name, "/other")
    # The marker names another project, so the server cannot claim the old one.
    (repo / ".ai-memory.toml").write_text(f'workspace = "{workspace}"\nproject = "{project}"\n')
    provider, notices = start_session(server, monkeypatch, repo)
    assert len(notices) == 1
    current = provider._client.project
    eventually(lambda: names(client, workspace), lambda found: current in found)
    provider.on_session_end()

    env = {**os.environ, "AI_MEMORY_DATA_DIR": str(tmp_path / "cli")}
    commands = [line for line in notices[0].splitlines() if line.startswith("  ai-memory ")]
    for command in commands:
        args = shlex.split(command)[1:]
        done = subprocess.run([BIN, *args], env=env, capture_output=True, text=True)
        if "active session's project" in done.stderr:
            done = subprocess.run([BIN, *args, "--force"], env=env, capture_output=True, text=True)
        assert done.returncode == 0, f"{command}: {done.stderr}"
    assert len(commands) == steps
    if workspace in ("occupied", "alias"):
        assert names(client, workspace)[stored] == unrelated_id
        assert client.has_hermes_sessions(workspace, name, "/other")
    assert not [found for found in names(client) if found.startswith(name)]
    counts = provider._client.briefing()["counts"]
    assert (counts["sessions"], counts["observations"] >= 5) == (2, True)
    provider.shutdown()


NATIVE_SCOPE_KEYS = (
    "workspace",
    "project",
    "project_src",
    "project_strategy",
    "identity",
    "identity_src",
    "identity_style",
    "aliases",
)


def native_scope(directory, home):
    """The scope the native hook client resolves, from its own dry run."""
    done = subprocess.run(
        [BIN, "hook", "--agent", "hermes", "--event", "session-start", "--check-capture"],
        input=json.dumps({"session_id": "s", "cwd": str(directory)}),
        env={**os.environ, "HOME": str(home), "AI_MEMORY_DATA_DIR": str(home / "data")},
        cwd=directory,
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(done.stdout)["scope"]


@pytest.mark.parametrize(
    "marker",
    [
        None,
        'workspace = "work"\n',
        'workspace = "work"\nproject = "platform"\n',
        'project_strategy = "repo-root"\n',
        'identity = "Acme/Platform"\n',
        'identity_style = "host_path"\n',
        'project = "platform"\naliases = ["old", "older"]\n',
        'aliases = ["old"]\n',
        'project = "platform"\naliases = ["-bad"]\n',
        '[capture]\nignore_paths = ["x/**"]\n',
        "[recall]\ndefault_global = true\n",
    ],
)
@pytest.mark.parametrize(
    "remote",
    [
        None,
        "git@github.com:Acme/API.git",
        "/srv/git/api.git",
        "gh:acme/api",
        # A vowel sign Rust keeps and str.isalnum drops (#3340).
        "git@lab.test:org/\u092d\u093e\u0930\u0924.git",
    ],
)
def test_the_plugin_routes_like_the_native_hook(isolated_environment, marker, remote):
    home = isolated_environment
    (home / ".gitconfig").write_text('[url "https://github.com/"]\n\tinsteadOf = gh:\n')
    repo = checkout(home / "src/api", remote or "unused")
    if remote is None:
        subprocess.run(["git", "remote", "remove", "origin"], cwd=repo, check=True)
    commit = ["commit", "-q", "--allow-empty", "--no-gpg-sign", "-m", "x"]
    user = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"]
    subprocess.run(["git", *user, *commit], cwd=repo, check=True)
    subprocess.run(["git", "worktree", "add", "-q", "../fix"], cwd=repo, check=True)
    (repo / "lib").mkdir()
    if marker:
        (home / "src/.ai-memory.toml").write_text(marker)
    for directory in (repo, repo / "lib", home / "src/fix"):
        native = native_scope(directory, home)
        sent = resolve_scope(str(directory)).capture_params
        for key in NATIVE_SCOPE_KEYS:
            assert (native.get(key) or None) == sent.get(key), (directory, key, native)


# -- #3144: read from the project the server stored the session in -----------


def session_in(server, monkeypatch, cwd, sessions_before):
    """Start, use and end a session in ``cwd``; wait until the server stored it."""
    provider, _ = start_session(server, monkeypatch, cwd)
    provider.sync_turn("business logic", "")
    provider.on_session_end()
    with AiMemoryClient(server, token="integration-token") as reader:
        eventually(
            lambda: sum(row["session_count"] for row in reader.projects("default")),
            lambda total: total > sessions_before,
        )
    return provider


def stored_sessions(server):
    with AiMemoryClient(server, token="integration-token") as reader:
        return sum(row["session_count"] for row in reader.projects("default"))


@pytest.mark.parametrize(
    ("marker", "first", "second", "remote", "expected"),
    [
        ('identity = "acme/shared-app"\n', "alpha", "beta", "https://github.com/acme/app", None),
        (
            'identity_style = "host_path"\n',
            "hp-api",
            "fix-login",
            "git@github.com:acme/hp-api.git",
            None,
        ),
        ("", "other", "other-worktree", "git@github.com:acme/other.git", "acme-other"),
    ],
    ids=["explicit", "host_path", "path-control"],
)
def test_a_second_checkout_reads_the_project_that_owns_its_identity(
    server, tmp_path, monkeypatch, marker, first, second, remote, expected
):
    projects = []
    for folder in (first, second):
        repo = checkout(tmp_path / folder, remote)
        (repo / ".ai-memory.toml").write_text(marker)
        provider = session_in(server, monkeypatch, repo, stored_sessions(server))
        projects.append(provider._client.project)
        last = provider
    owner = expected or first
    assert projects == [owner, owner]
    counts = eventually(lambda: last._client.briefing().get("counts", {}), lambda c: c)
    assert counts["sessions"] == 2
    last.shutdown()


def test_a_repository_subdirectory_reads_the_root_project(server, tmp_path, monkeypatch):
    repo = tmp_path / "subproj"
    repo.mkdir()
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    sub = repo / "sub"
    sub.mkdir()
    projects = []
    for cwd in (repo, sub):
        provider = session_in(server, monkeypatch, cwd, stored_sessions(server))
        projects.append(provider._client.project)
    assert projects == ["subproj", "subproj"]
    assert provider._client.briefing()["counts"]["sessions"] == 2
    provider.shutdown()


def test_the_scope_lookup_needs_the_servers_token(server, tmp_path):
    params = {"agent": "hermes", "cwd": str(tmp_path)}
    assert httpx.get(f"{server}/scope", params=params).status_code == 401
    wrong = {"authorization": "Bearer wrong-token"}
    assert httpx.get(f"{server}/scope", params=params, headers=wrong).status_code == 401
    # Control: with the token, an unopened scope is simply not found.
    good = {"authorization": "Bearer integration-token"}
    assert httpx.get(f"{server}/scope", params=params, headers=good).status_code == 404
