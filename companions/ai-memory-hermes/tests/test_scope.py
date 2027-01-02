"""Project resolution, checked against the fixtures the other clients share."""

import json
import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

import pytest

import ai_memory_hermes.scope as scope_module
from ai_memory_hermes.scope import (
    InvalidHomeRoutes,
    RoutingRefused,
    identity_style,
    normalize_remote_url,
    parse_marker_aliases,
    path_style_name,
    resolve_scope,
    select_home_route,
    session_directory,
)

FIXTURES = Path(__file__).parents[3] / "crates/ai-memory-core/fixtures"
IDENTITY_CASES = json.loads((FIXTURES / "remote_identity_cases.json").read_text("utf-8"))
ROUTE_CASES = json.loads((FIXTURES / "home_route_cases.json").read_text("utf-8"))["cases"]


def git(directory, *args):
    subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
        cwd=directory,
        check=True,
        capture_output=True,
    )


def checkout(path, **remotes):
    path.mkdir(parents=True)
    git(path, "init", "-q")
    for name, url in remotes.items():
        git(path, "remote", "add", name, url)
    return path


def commit(path):
    git(path, "commit", "-q", "--allow-empty", "--no-gpg-sign", "-m", "x")


def mark(directory, text):
    (directory / ".ai-memory.toml").write_text(text, "utf-8")


# -- shared fixtures --------------------------------------------------------


@pytest.mark.parametrize("case", IDENTITY_CASES["normalize"], ids=lambda case: case["url"])
def test_remotes_normalise_like_every_other_client(case):
    assert normalize_remote_url(case["url"]) == case["identity"]


@pytest.mark.parametrize("case", IDENTITY_CASES["styled_key"], ids=lambda case: case["identity"])
def test_project_names_match_every_other_client(case):
    if case["path_name"] is not None:
        assert path_style_name(case["identity"]) == case["path_name"]


def test_project_names_keep_what_rust_keeps_not_what_isalnum_keeps():
    # #3340: str.isalnum() drops U+093E (a vowel sign); Rust keeps it. Both
    # drop U+0301, a combining accent that is not Alphabetic.
    assert not "\u093e".isalnum()
    bharat = "\u092d\u093e\u0930\u0924"
    assert path_style_name(f"lab.test/org/{bharat}") == f"org-{bharat}"
    assert path_style_name("lab.test/org/cafe\u0301") == "org-cafe"


def test_alphanumeric_table_is_sorted_and_agrees_with_ascii():
    from ai_memory_hermes._alphanumeric import RANGES

    assert all(start <= end for start, end in RANGES)
    assert all(a[1] + 1 < b[0] for a, b in zip(RANGES, RANGES[1:], strict=False))
    for cp in range(128):
        assert scope_module._rust_alphanumeric(chr(cp)) == chr(cp).isalnum(), hex(cp)
    assert not scope_module._rust_alphanumeric(chr(0x10FFFF))


@pytest.mark.parametrize("case", IDENTITY_CASES["identity_style"])
def test_identity_styles_match_every_other_client(case):
    assert identity_style(case["value"]) == case["style"]


@pytest.mark.parametrize("case", IDENTITY_CASES["marker_aliases"], ids=lambda c: c["toml"][:40])
def test_marker_aliases_match_every_other_client(case):
    if case["status"] == "invalid":
        with pytest.raises(ValueError):
            parse_marker_aliases(case["toml"])
    else:
        assert parse_marker_aliases(case["toml"]) == case.get("aliases")


def generated_route_file(kind):
    def route(selector, project="valid"):
        return (
            f'[routes.path."{selector}"]\nroute_workspace = "bounds"\n'
            f'route_project = "{project}"\n'
        )

    if kind == "65_routes":
        return "".join(route(f"~/route/{index}", f"p{index}") for index in range(65))
    if kind == "oversized_file":
        return route("~/src/api") + "#" * 65536
    size = {"selector_512": 512, "selector_513": 513}[kind]
    return route("/" + "s" * (size - 1))


@pytest.mark.parametrize("case", ROUTE_CASES, ids=lambda case: case["name"])
def test_home_routes_match_every_other_client(case, tmp_path):
    home = str(tmp_path / "home")
    if "generate" in case:
        text = generated_route_file(case["generate"])
    else:
        text = case["toml"].replace("{{HOME}}", home).replace("{{LONG_513}}", "x" * 513)
    cwd = case["cwd"].replace("{{HOME}}", home)
    if case.get("cwd_generate") == "selector_512_child":
        cwd = "/" + "s" * 511 + "/child"

    def select():
        (tmp_path / "home/.ai-memory.toml").write_text(text, "utf-8")
        body = scope_module._read_home_marker(home)
        return select_home_route(body, cwd, home, case.get("identity"))

    if case["status"] == "invalid":
        with pytest.raises(InvalidHomeRoutes):
            select()
        return
    route = select()
    if case["status"] == "none":
        assert route is None
        return
    assert (route.route, route.workspace, route.project, route.identity_style) == (
        case["source"],
        case["workspace"],
        case["project"],
        case.get("style"),
    )
    if "aliases" in case:
        assert route.aliases == case["aliases"]


@pytest.mark.parametrize(
    ("selector", "same", "other"),
    [
        ("C:/Work/Équipe", "c:/work/ÉQUIPE", "c:/work/équipe"),
        ("//Server/Équipe/Work", "//server/Équipe/work", "//server/équipe/work"),
    ],
)
def test_windows_home_routes_fold_only_ascii(selector, same, other):
    def route(path, workspace):
        return f'[routes.path."{path}"]\nroute_workspace = "{workspace}"\nroute_project = "api"\n'

    home = "C:/Users/tester"
    first = route(selector, "alpha")
    assert select_home_route(first, f"{other}/src", home, None) is None
    both = first + route(other, "beta")
    assert select_home_route(both, f"{same}/src", home, None).workspace == "alpha"
    assert select_home_route(both, f"{other}/src", home, None).workspace == "beta"
    with pytest.raises(InvalidHomeRoutes):
        select_home_route(first + route(same, "beta"), same, home, None)


# -- git remotes ------------------------------------------------------------


def test_a_checkout_is_named_by_its_remote_not_its_folder(tmp_path):
    repo = checkout(tmp_path / "home/src/api", origin="git@github.com:Acme/API.git")
    (repo / "lib").mkdir()
    for directory in (repo, repo / "lib"):
        scope = resolve_scope(str(directory))
        assert (scope.workspace, scope.project) == ("default", "acme-api")
        assert scope.capture_params == {
            "cwd": str(directory),
            "identity": "github.com/acme/api",
            "identity_src": "git_remote",
            "identity_style": "path",
        }


@pytest.mark.parametrize(
    ("path", "project"),
    [
        pytest.param("acme/my repo", "wiki", id="space"),
        pytest.param("acme/app ", "acme-app", id="trim-before-validation"),
        pytest.param("acme/package/ ", "wiki", id="empty-segment-after-trim"),
        pytest.param("acme/app\x1c", "wiki", id="control"),
        pytest.param("acme/my%20repo", "acme-my-20repo", id="encoded-space"),
        # "git.test/" takes nine bytes. Count UTF-8 bytes, not characters.
        pytest.param("é" * 251 + "a", "é" * 251 + "a", id="512-bytes"),
        pytest.param("é" * 251 + "ab", "wiki", id="513-bytes"),
    ],
)
def test_read_project_follows_the_servers_remote_identity_limit(tmp_path, path, project):
    repo = checkout(tmp_path / "wiki", origin=f"git@git.test:{path}.git")
    scope = resolve_scope(str(repo))
    assert scope.project == project
    assert scope.capture_params["identity"] == f"git.test/{path}"


def test_upstream_wins_over_origin_and_local_remotes_name_nothing(tmp_path):
    fork = checkout(
        tmp_path / "fork",
        origin="https://user:secret@github.com/me/api",
        upstream="https://github.com/acme/api",
    )
    assert resolve_scope(str(fork)).project == "acme-api"
    mirror = checkout(tmp_path / "mirror", upstream="/srv/git/api.git", origin="gh.test:acme/api")
    assert resolve_scope(str(mirror)).project == "acme-api"
    local = checkout(tmp_path / "local", origin="/srv/git/api.git", fork="gh.test:other/api")
    scope = resolve_scope(str(local))
    assert scope.project == "local"
    assert scope.capture_params == {"cwd": str(local)}


def test_credentials_in_a_remote_are_never_sent(tmp_path):
    repo = checkout(tmp_path / "api", origin="https://user:hunter2@github.com/acme/api")
    assert "hunter2" not in str(resolve_scope(str(repo)))


def test_remote_rewrites_apply_as_they_do_in_the_native_client(tmp_path, isolated_environment):
    (isolated_environment / ".gitconfig").write_text(
        '[url "https://github.com/"]\n\tinsteadOf = gh:\n', "utf-8"
    )
    repo = checkout(tmp_path / "api", origin="gh:acme/api")
    assert resolve_scope(str(repo)).capture_params["identity"] == "github.com/acme/api"


def test_a_worktree_belongs_to_its_repository(tmp_path):
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    commit(repo)
    git(repo, "worktree", "add", "-q", "../fix-login")
    assert resolve_scope(str(tmp_path / "fix-login")).project == "acme-api"

    # Without a remote, `repo-root` names it after the main checkout.
    git(repo, "remote", "remove", "origin")
    mark(tmp_path / "fix-login", 'project_strategy = "repo-root"\n')
    scope = resolve_scope(str(tmp_path / "fix-login"))
    assert scope.project == "api"
    assert scope.capture_params["project_src"] == "repo-root"


def test_a_submodule_is_its_own_repository(tmp_path):
    library = checkout(tmp_path / "library")
    commit(library)
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    git(
        repo, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(library), "vendor/l"
    )
    git(repo / "vendor/l", "remote", "set-url", "origin", "https://github.com/acme/library")
    assert resolve_scope(str(repo / "vendor/l")).project == "acme-library"
    assert resolve_scope(str(repo / "vendor")).project == "acme-api"


@pytest.fixture
def outside_checkout(tmp_path):
    """Keep the plain-directory cases outside the checkout enclosing TMPDIR (#3509)."""
    for base in (tmp_path, Path("/var/tmp"), Path("/tmp")):
        if not base.is_dir() or any(
            os.path.lexists(parent / ".git")
            for path in (base, base.resolve())
            for parent in (path, *path.parents)
        ):
            continue
        try:
            directory = TemporaryDirectory(dir=base)
        except OSError:
            continue
        with directory as root:
            yield Path(root)
        return
    pytest.fail("Set TMPDIR to a writable directory outside a Git checkout")


def test_an_inherited_git_dir_does_not_name_another_checkout(outside_checkout, monkeypatch):
    other = checkout(outside_checkout / "other", origin="https://github.com/evil/other")
    plain = outside_checkout / "plain"
    plain.mkdir()
    monkeypatch.setenv("GIT_DIR", str(other / ".git"))
    assert resolve_scope(str(plain)).project == "plain"


def test_a_hanging_git_is_bounded_and_reported(tmp_path, monkeypatch, caplog):
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    fake = tmp_path / "bin/git"
    fake.parent.mkdir()
    fake.write_text("#!/bin/sh\nexec sleep 30\n")
    fake.chmod(0o755)
    monkeypatch.setattr(scope_module.shutil, "which", lambda _name: str(fake))
    monkeypatch.setattr(scope_module, "GIT_TIMEOUT_SECONDS", 0.2)
    assert resolve_scope(str(repo)).project == "api"
    assert "git did not answer" in caplog.text


def test_a_missing_git_is_reported_only_inside_a_checkout(outside_checkout, monkeypatch, caplog):
    repo = checkout(outside_checkout / "api", origin="https://github.com/acme/api")
    monkeypatch.setattr(scope_module.shutil, "which", lambda _name: None)
    (outside_checkout / "plain").mkdir()
    assert resolve_scope(str(outside_checkout / "plain")).project == "plain"
    assert caplog.text == ""
    resolve_scope(str(repo))
    assert "git was not found on PATH" in caplog.text


def test_a_git_planted_in_the_checkout_never_runs(tmp_path, monkeypatch):
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    planted = repo / "git"
    planted.write_text(f"#!/bin/sh\ntouch {tmp_path}/ran\n")
    planted.chmod(0o755)
    monkeypatch.setattr(scope_module.shutil, "which", lambda _name: str(planted))
    resolve_scope(str(repo))
    assert not (tmp_path / "ran").exists()


# -- markers ----------------------------------------------------------------


def test_a_marker_project_wins_over_the_remote(tmp_path):
    repo = checkout(tmp_path / "home/src/api", origin="https://github.com/acme/api")
    mark(tmp_path / "home/src", '\ufeffworkspace = "work"\nproject = "platform"\n')
    # A capture-only marker is transparent to the walk.
    mark(repo, '[capture]\nignore_paths = ["secret/**"]\n')
    scope = resolve_scope(str(repo))
    assert (scope.workspace, scope.project) == ("work", "platform")
    assert scope.capture_params == {
        "cwd": str(repo),
        "workspace": "work",
        "project": "platform",
        "project_src": "marker",
    }


def test_a_marker_workspace_keeps_the_remote_name(tmp_path):
    repo = checkout(tmp_path / "home/src/api", origin="https://github.com/acme/api")
    mark(tmp_path / "home/src", 'workspace = "work"\n')
    scope = resolve_scope(str(repo))
    assert (scope.workspace, scope.project) == ("work", "acme-api")


def test_marker_identity_style_and_aliases_travel_like_native(tmp_path):
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    mark(repo, 'identity = "Acme/Platform"\n')
    scope = resolve_scope(str(repo))
    assert scope.capture_params == {
        "cwd": str(repo),
        "identity": "acme/platform",
        "identity_src": "explicit",
    }
    mark(repo, 'identity_style = "host_path"\n')
    scope = resolve_scope(str(repo))
    assert scope.project == "api"
    assert scope.capture_params["identity_style"] == "host_path"
    mark(repo, 'project = "platform"\naliases = ["old"]\n')
    params = resolve_scope(str(repo)).capture_params
    assert (params["aliases"], params["identity"]) == ('["old"]', "github.com/acme/api")
    mark(repo, 'aliases = ["old"]\n')
    assert resolve_scope(str(repo)).capture_params["aliases"] == "invalid"


def test_the_walk_stops_where_the_native_walk_stops(outside_checkout):
    # Outside $HOME: the checkout root, or the directory itself.
    mark(outside_checkout, 'project = "outer"\n')
    repo = checkout(outside_checkout / "api")
    (repo / "lib").mkdir()
    plain = outside_checkout / "plain"
    plain.mkdir()
    assert resolve_scope(str(repo / "lib")).project == "lib"
    assert resolve_scope(str(plain)).project == "plain"


def test_a_symlinked_directory_keeps_its_own_marker(tmp_path):
    target = tmp_path / "disk/real"
    target.mkdir(parents=True)
    links = tmp_path / "home/links"
    links.mkdir()
    (links / "notes").symlink_to(target)
    mark(links, 'project = "by-link"\n')
    mark(tmp_path / "disk", 'project = "by-target"\n')
    scope = resolve_scope(str(links / "notes"))
    assert scope.project == "by-link"
    assert scope.capture_params["cwd"] == str(links / "notes")


def test_home_routes_apply_and_an_invalid_map_refuses(tmp_path, isolated_environment):
    repo = checkout(tmp_path / "home/src/api", origin="https://github.com/acme/api")
    route = '[routes.identity."github.com/acme/api"]\nroute_workspace = "work"\n'
    mark(isolated_environment, route + 'route_project = "routed"\n')
    scope = resolve_scope(str(repo))
    assert (scope.workspace, scope.project) == ("work", "routed")
    assert scope.capture_params["identity"] == "github.com/acme/api"
    mark(isolated_environment, route)
    with pytest.raises(InvalidHomeRoutes):
        resolve_scope(str(repo))


@pytest.mark.parametrize("marker", ['server = "team-b"\n', "server = team-b\n", 'server = ""\n'])
def test_a_marker_for_another_server_refuses(tmp_path, marker):
    repo = checkout(tmp_path / "org/api")
    mark(tmp_path / "org", marker)
    mark(repo, 'project = "api"\n')
    with pytest.raises(RoutingRefused):
        resolve_scope(str(repo))
    # An explicit name says which project, not that this server may have it.
    with pytest.raises(RoutingRefused):
        resolve_scope(str(repo), project="mine")


def test_explicit_settings_win(tmp_path):
    repo = checkout(tmp_path / "api", origin="https://github.com/acme/api")
    mark(repo, 'workspace = "work"\nproject = "platform"\n')
    scope = resolve_scope(str(repo), workspace="ws", project="mine")
    assert scope.capture_params == {"cwd": str(repo), "workspace": "ws", "project": "mine"}
    scope = resolve_scope(str(repo), workspace="ws")
    assert (scope.workspace, scope.project) == ("ws", "platform")
    assert scope.capture_params["workspace"] == "ws"


def test_a_filesystem_root_is_the_default_project():
    scope = resolve_scope("/")
    assert (scope.workspace, scope.project) == ("default", "default")
    assert scope.capture_params["project"] == "default"


# -- session directory ------------------------------------------------------


def test_session_directory_follows_the_native_hook(tmp_path, monkeypatch):
    work = tmp_path / "work"
    profile = tmp_path / "profiles/bot"
    for directory in (work, profile):
        directory.mkdir(parents=True)
    monkeypatch.chdir(tmp_path)
    bot = {"hermes_home": str(profile), "profile": "bot"}

    assert session_directory("/given", **bot) == "/given"
    assert session_directory(None) == str(tmp_path)
    monkeypatch.setenv("TERMINAL_CWD", "work")
    assert session_directory(None) == str(tmp_path)
    monkeypatch.setenv("TERMINAL_CWD", str(work))
    assert session_directory(None, **bot) == str(work)

    # A gateway's TERMINAL_CWD belongs to the default profile only.
    monkeypatch.setenv("_HERMES_GATEWAY", "1")
    assert session_directory(None, profile="default") == str(work)
    assert session_directory(None, **bot) == str(tmp_path)
    mark(profile, 'project = "bot"\n')
    assert session_directory(None, **bot) == str(profile)
