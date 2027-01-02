"""History stored under the folder name by earlier builds is reported, not moved."""

import httpx
import pytest

from ai_memory_hermes.client import AiMemoryClient
from ai_memory_hermes.upgrade import split_notice

OLD_ID = "01a2961c-7b39-74b6-a4c4-9761b4db4404"


def client_for(projects, sessions, *, workspace="default", project="acme-api"):
    """A server holding ``projects`` whose session list is ``sessions``."""

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET", "the check must not change anything"
        if request.url.path == "/api/v1/projects":
            asked = request.url.params["workspace"]
            return httpx.Response(
                200,
                json=[
                    {"workspace_name": ws, "project_name": name, "project_id": id_}
                    for ws, name, id_ in projects
                    if ws == asked
                ],
            )
        assert request.url.params["include_open"] == "true"
        offset = int(request.url.params.get("offset", 0))
        limit = min(int(request.url.params["limit"]), 100)
        return httpx.Response(200, json={"sessions": sessions[offset : offset + limit]})

    http = httpx.Client(transport=httpx.MockTransport(handler), base_url="http://server")
    return AiMemoryClient("http://server", workspace=workspace, project=project, http_client=http)


HERE = [{"agent_kind": "hermes", "cwd": "/work/api"}]
OLD = [("default", "api", OLD_ID), ("default", "acme-api", "new")]


def notice(client, cwd="/work/api", workspace=None, project=None):
    return split_notice(client, cwd=cwd, workspace=workspace, project=project)


def commands(text):
    return [line.strip() for line in text.splitlines() if line.startswith("  ")]


def test_a_split_prints_the_lossless_merge():
    assert commands(notice(client_for(OLD, HERE))) == [
        f"ai-memory merge-project --workspace default --from-project-id {OLD_ID} "
        "--into acme-api --confirm"
    ]


def test_a_pending_git_rename_is_not_a_split():
    # The project list can predate the rename. The old name still resolves
    # to this directory's sessions after the rename, through its alias.
    client = client_for(OLD[:1], HERE)
    client.capture_params = {
        "cwd": "/work/api",
        "identity": "github.com/acme/api",
        "identity_src": "git_remote",
        "identity_style": "path",
    }
    assert notice(client) is None


GIT_REMOTE = {
    "cwd": "/work/api",
    "identity": "github.com/acme/api",
    "identity_src": "git_remote",
    "identity_style": "path",
}


def test_a_git_rename_still_reports_two_distinct_projects():
    # Both names listed as one project (an alias) is the rename itself.
    alias = client_for([*OLD[:1], ("default", "acme-api", OLD_ID)], HERE)
    alias.capture_params = dict(GIT_REMOTE)
    assert notice(alias) is None
    # Control: two distinct projects are a real split, even under Git naming.
    split = client_for(OLD, HERE)
    split.capture_params = dict(GIT_REMOTE)
    assert commands(notice(split)) == [
        f"ai-memory merge-project --workspace default --from-project-id {OLD_ID} "
        "--into acme-api --confirm"
    ]
    # Control: a remote naming another repository is not this rename.
    other = client_for(OLD[:1], HERE)
    other.capture_params = {**GIT_REMOTE, "identity": "github.com/acme/web"}
    assert notice(other) is not None


def test_names_starting_with_a_dash_are_option_values_even_after_shell_parsing():
    projects = [("default", "-api", OLD_ID), ("-team", "-api", "busy")]
    sessions = [{"agent_kind": "hermes", "cwd": "/work/-api"}]
    client = client_for(projects, sessions, workspace="-team", project="-shared project")
    assert commands(notice(client, cwd="/work/-api")) == [
        f"ai-memory rename-project --workspace default --project-id {OLD_ID} --to=-api-hermes-old",
        f"ai-memory move-project --from-workspace default --project-id {OLD_ID} "
        "--to-workspace=-team --confirm",
        f"ai-memory merge-project --workspace=-team --from-project-id {OLD_ID} "
        "--into='-shared project' --confirm",
    ]


def test_another_workspace_is_moved_before_it_is_merged():
    text = notice(client_for(OLD, HERE, workspace="my work", project="platform"))
    assert commands(text) == [
        f"ai-memory move-project --from-workspace default --project-id {OLD_ID} "
        "--to-workspace 'my work' --confirm",
        f"ai-memory merge-project --workspace 'my work' --from-project-id {OLD_ID} "
        "--into platform --confirm",
    ]


def test_the_same_name_in_another_workspace_is_renamed_first():
    # Moving onto an existing name copies and purges instead of moving.
    text = notice(client_for(OLD, HERE, workspace="work", project="api"))
    assert [command.split()[1] for command in commands(text)] == [
        "rename-project",
        "move-project",
        "merge-project",
    ]
    assert "--to api-hermes-old" in commands(text)[0]


def test_git_basename_blocks_the_move_before_and_after_the_first_capture_lands():
    # /projects lists only acme-api, but move-project also resolves its alias api.
    for projects in (OLD[:1], [*OLD[:1], ("work", "acme-api", "new")]):
        client = client_for(projects, HERE, workspace="work")
        client.capture_params = dict(GIT_REMOTE)
        steps = commands(notice(client))
        assert [step.split()[1] for step in steps] == [
            "rename-project",
            "move-project",
            "merge-project",
        ]
        assert "--to api-hermes-old" in steps[0]


def test_git_path_key_can_block_a_move_to_a_differently_named_target():
    projects = [("default", "acme-api", OLD_ID), ("work", "platform", "new")]
    sessions = [{"agent_kind": "hermes", "cwd": "/work/acme-api"}]
    client = client_for(projects, sessions, workspace="work", project="platform")
    client.capture_params = {**GIT_REMOTE, "cwd": "/work/acme-api"}
    assert "--to acme-api-hermes-old" in commands(notice(client, cwd="/work/acme-api"))[0]


def test_no_rename_for_an_unrelated_remote_or_a_non_git_project():
    for params in (
        {**GIT_REMOTE, "identity": "github.com/acme/worker"},
        {**GIT_REMOTE, "identity_src": "explicit"},
        {**GIT_REMOTE, "identity": "github.com/my org/api"},
        {"workspace": "work", "project": "platform"},
    ):
        client = client_for(OLD[:1], HERE, workspace="work", project="platform")
        client.capture_params = params
        assert commands(notice(client))[0].startswith("ai-memory move-project ")


def test_an_unrelated_destination_project_can_also_block_the_move():
    projects = [
        *OLD,
        ("work", "api", "unrelated"),
        ("default", "api-hermes-old", "busy"),
        ("work", "api-hermes-old-2", "taken"),
    ]
    steps = commands(notice(client_for(projects, HERE, workspace="work", project="platform")))
    assert steps == [
        f"ai-memory rename-project --workspace default --project-id {OLD_ID} --to api-hermes-old-3",
        f"ai-memory move-project --from-workspace default --project-id {OLD_ID} "
        "--to-workspace work --confirm",
        f"ai-memory merge-project --workspace work --from-project-id {OLD_ID} "
        "--into platform --confirm",
    ]


@pytest.mark.parametrize("status", [200, 404, 503])
def test_only_a_resolved_alias_blocks_a_move_even_when_no_sessions_are_visible(status):
    checked = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        if request.url.path == "/api/v1/projects":
            if request.url.params["workspace"] == "default":
                return httpx.Response(200, json=[{"project_name": "api", "project_id": OLD_ID}])
            return httpx.Response(200, json=[{"project_name": "other-api", "project_id": "p"}])
        if request.url.path == "/api/v1/workspaces/default/projects/api/sessions":
            return httpx.Response(200, json={"sessions": HERE})
        checked.append((request.url.path, request.url.params["limit"]))
        return httpx.Response(status, json={"sessions": []})

    with httpx.Client(transport=httpx.MockTransport(handler), base_url="http://server") as http:
        client = AiMemoryClient("http://server", workspace="team", project="new", http_client=http)
        steps = commands(notice(client))
    assert checked == [("/api/v1/workspaces/team/projects/api/sessions", "1")]
    assert steps[0].startswith("ai-memory rename-project ") == (status == 200)


def test_nothing_is_reported_without_this_directorys_own_sessions():
    # Same name: nothing changed. No old project: nothing to repair.
    assert notice(client_for(OLD, HERE, project="api")) is None
    assert notice(client_for(OLD[1:], HERE)) is None
    # The folder name is another repository's project, or another agent's.
    assert notice(client_for(OLD, [{"agent_kind": "hermes", "cwd": "/other/api"}])) is None
    assert notice(client_for(OLD, [{"agent_kind": "codex", "cwd": "/work/api"}])) is None


def test_an_explicit_project_is_not_a_split():
    client = client_for([("default", "mine", OLD_ID)], HERE, project="mine")
    assert notice(client, project="mine") is None


def test_sessions_that_had_no_directory_are_named_as_such():
    client = client_for([("default", "default", OLD_ID)], [{"agent_kind": "hermes", "cwd": None}])
    assert "sessions that had no directory are in project default/default" in notice(
        client, cwd=None
    )


def test_an_unreadable_server_reports_nothing():
    transport = httpx.MockTransport(lambda _request: httpx.Response(500, text="boom"))
    http = httpx.Client(transport=transport, base_url="http://server")
    client = AiMemoryClient("http://server", project="acme-api", http_client=http)
    assert notice(client) is None


def test_notice_finds_an_older_session_past_the_api_limit():
    newer = [{"agent_kind": "codex", "cwd": "/work/api", "session_id": str(i)} for i in range(100)]
    client = client_for(OLD, newer + HERE)
    assert notice(client) is not None
    assert notice(client_for(OLD, newer)) is None


def test_notice_stops_when_a_server_ignores_the_offset():
    offsets = []

    def handler(request: httpx.Request) -> httpx.Response:
        offsets.append(request.url.params["offset"])
        assert len(offsets) <= 2
        return httpx.Response(200, json={"sessions": [{"agent_kind": "codex"}] * 100})

    http = httpx.Client(transport=httpx.MockTransport(handler), base_url="http://server")
    client = AiMemoryClient("http://server", http_client=http)
    assert not client.has_hermes_sessions("default", "api", "/work/api")
    assert offsets == ["0", "100"]


def test_notice_gives_up_after_a_bounded_number_of_pages():
    offsets = []

    def handler(request: httpx.Request) -> httpx.Response:
        offset = request.url.params["offset"]
        offsets.append(offset)
        assert len(offsets) <= 20
        return httpx.Response(
            200, json={"sessions": [{"agent_kind": "codex", "cwd": offset}] * 100}
        )

    http = httpx.Client(transport=httpx.MockTransport(handler), base_url="http://server")
    client = AiMemoryClient("http://server", http_client=http)
    assert not client.has_hermes_sessions("default", "api", "/work/api")
    assert len(offsets) == 20
