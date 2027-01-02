"""Which ai-memory project a session directory belongs to.

A Python port of the native hook client's resolution, so a Hermes session lands
in the project every other agent uses for that checkout:

* marker walk and home routes: ``crates/ai-memory-cli/src/marker.rs``
* query parameters: ``hook_scope_from_selection`` in
  ``crates/ai-memory-cli/src/commands/hook_capture.rs``
* remote normalisation and naming:
  ``crates/ai-memory-core/src/repository_identity.rs``

The tests read the fixtures those clients share
(``crates/ai-memory-core/fixtures/``), so a rule changed there fails here.
Paths are normalised lexically, never through symlinks: the server compares
them with paths other clients report unresolved.
"""

from __future__ import annotations

import bisect
import json
import logging
import os
import re
import shutil
import subprocess
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from string import ascii_lowercase, ascii_uppercase

from ._alphanumeric import RANGES as _ALPHANUMERIC_RANGES

log = logging.getLogger("ai_memory_hermes")

MARKER_FILENAME = ".ai-memory.toml"
DEFAULT_WORKSPACE = "default"
DEFAULT_PROJECT = "default"

#: Upper bound on each ``git`` call; at most two run per session.
GIT_TIMEOUT_SECONDS = 2.0

# A marker declaring one of these ends the walk; a `[capture]`-only one does
# not. Kept equal to marker.rs by
# `settings_marker_keys_match_across_every_client`.
SETTINGS_MARKER_QUOTED_KEYS = (
    "workspace",
    "project",
    "project_strategy",
    "drop_subagent_captures",
    "identity",
    "identity_style",
    "select",
)
SETTINGS_MARKER_FLAG_KEYS = (
    "default_global",
    "inject_on_session_start",
    "inject_on_subagent_start",
    "max_chars",
    "contribute",
    "consume",
    "deliver_on_session_start",
    "inbox_notice_on_prompt",
    "default_result_limit",
    "min_relevance",
    "extra_scopes",
    "include_extra_scopes",
    "attach_direct_launches",
    "lease_idle_secs",
)

MAX_HOME_ROUTES = 64
MAX_ROUTE_SELECTOR_BYTES = 512
MAX_ROUTE_VALUE_BYTES = 512
MAX_HOME_ROUTE_FILE_BYTES = 64 * 1024
MAX_MARKER_ALIASES = 16
MAX_MARKER_ALIAS_BYTES = 128
MAX_IDENTITY_BYTES = 512


class RoutingRefused(Exception):
    """The operator's routing cannot be honoured, so nothing may be sent."""


class InvalidHomeRoutes(RoutingRefused):
    def __init__(self) -> None:
        super().__init__("the home .ai-memory.toml route map is invalid")


# -- repository identity ----------------------------------------------------


def normalize_remote_url(url: str) -> str | None:
    """``git@github.com:Acme/API.git`` -> ``github.com/acme/api``.

    ``None`` for a remote that names a local path. Credentials in the URL are
    dropped here, so they never leave the machine.
    """
    scheme, separator, rest = url.strip().partition("://")
    if not separator:
        rest = scheme
    elif scheme.lower() == "file":
        return None
    authority_end = rest.find("/")
    if authority_end < 0:
        authority_end = len(rest)
    rest = rest[rest.rfind("@", 0, authority_end) + 1 :]
    if separator:
        host, _, path = rest.partition("/")
        name, colon, port = host.rpartition(":")
        if colon and re.fullmatch(r"[0-9]*", port):
            host = name
        if not host or not path:
            return None
    else:
        host, colon, path = rest.partition(":")
        # One character before the colon is a Windows drive letter.
        if not colon or "/" in host or len(host) <= 1 or not path or "\\" in path:
            return None
    identity = f"{host}/{path}".lower().rstrip("/").removesuffix(".git").rstrip("/")
    identity = re.sub(r"/{2,}", "/", identity)
    return identity if "/" in identity else None


def _accepted_remote(identity: str) -> bool:
    """Mirror accept_wire_identity for a normalized Git remote.

    Keep sending what the native hook sends. Only derive the read project
    from a remote the server accepts when routing the capture.
    """
    # Rust trims Unicode whitespace before checking bytes and path segments.
    # Python's strip also drops four ASCII separators that Rust rejects.
    if re.search(r"[\x1c-\x1f]", identity):
        return False
    identity = identity.strip()
    return (
        len(identity.encode()) <= MAX_IDENTITY_BYTES
        and all(identity.split("/"))
        and not re.search(r"[\s\x00-\x1f\x7f-\x9f]", identity)
    )


_ALPHANUMERIC_STARTS = tuple(start for start, _ in _ALPHANUMERIC_RANGES)


def _rust_alphanumeric(c: str) -> bool:
    """Rust's ``char::is_alphanumeric``, which the server names projects with.

    Not ``str.isalnum``: that rejects vowel signs such as U+093E, which Rust
    keeps, and follows the Python build's Unicode version (#3340).
    """
    cp = ord(c)
    index = bisect.bisect_right(_ALPHANUMERIC_STARTS, cp) - 1
    return index >= 0 and cp <= _ALPHANUMERIC_RANGES[index][1]


def path_style_name(identity: str) -> str:
    """The canonical project name: the whole repository path without its host."""
    _, _, path = identity.partition("/")
    joined = "-".join(segment for segment in (path or identity).split("/") if segment)
    kept = "".join(c if _rust_alphanumeric(c) or c in "-_." else "-" for c in joined)
    return re.sub(r"-{2,}", "-", kept).strip("-") or "repository"


def identity_style(raw: str | None) -> str | None:
    value = (raw or "").strip()
    return value if value in ("path", "host_path") else None


def parse_marker_aliases(text: str) -> list[str] | None:
    """The marker's root-level ``aliases``; ``None`` when absent.

    Raises ``ValueError`` for anything outside the deliberately small portable
    grammar: one declaration, on one line, before any table, no escapes.
    """
    found: list[str] | None = None
    in_table = False
    for line in _lines(text):
        trimmed = line.lstrip("\ufeff").strip()
        in_table = in_table or trimmed.startswith("[")
        key, separator, value = trimmed.partition("=")
        if not separator or key.strip() != "aliases":
            continue
        if in_table or found is not None or "\\" in value:
            raise ValueError("invalid marker aliases")
        parsed = json.loads(value)
        if (
            not isinstance(parsed, list)
            or len(parsed) > MAX_MARKER_ALIASES
            or not all(isinstance(item, str) for item in parsed)
        ):
            raise ValueError("invalid marker aliases")
        found = []
        for item in parsed:
            alias = item.strip()
            if len(alias) > MAX_MARKER_ALIAS_BYTES or not re.fullmatch(
                r"[A-Za-z0-9][A-Za-z0-9._-]*", alias
            ):
                raise ValueError("invalid marker alias")
            if alias not in found:
                found.append(alias)
    return found


# -- marker text ------------------------------------------------------------


def _lines(text: str) -> Iterator[str]:
    # Not splitlines(): it also breaks on characters the Rust reader keeps.
    for line in text.split("\n"):
        yield line.removesuffix("\r")


def _assigned(line: str, key: str) -> str | None:
    """What follows ``key =`` on a line, or ``None`` when it assigns another key."""
    trimmed = line.lstrip("\ufeff").lstrip()
    if not trimmed.startswith(key):
        return None
    rest = trimmed[len(key) :].lstrip()
    return rest[1:] if rest.startswith("=") else None


def _quoted_key(text: str, key: str) -> str | None:
    for line in _lines(text):
        value = (_assigned(line, key) or "").lstrip()
        if value.startswith('"') and '"' in value[1:]:
            return value[1:].partition('"')[0]
    return None


def _has_flag(text: str, key: str) -> bool:
    return any(
        (_assigned(line, key) or "").partition("#")[0].strip().strip('"') for line in _lines(text)
    )


def _selects_server(text: str) -> bool:
    return any(_assigned(line, "server") is not None for line in _lines(text))


def _declares_settings(text: str) -> bool:
    return (
        any(_quoted_key(text, key) is not None for key in SETTINGS_MARKER_QUOTED_KEYS)
        or any(_has_flag(text, key) for key in SETTINGS_MARKER_FLAG_KEYS)
        or _selects_server(text)
        or any(_assigned(line, "aliases") is not None for line in _lines(text))
    )


# -- marker walk ------------------------------------------------------------


def _is_within(path: str, root: str) -> bool:
    return path == root or path.startswith(root.rstrip(os.sep) + os.sep)


def _ancestors(directory: str) -> Iterator[str]:
    while True:
        yield directory
        parent = os.path.dirname(directory)
        if parent == directory:
            return
        directory = parent


def _checkout_root(directory: str) -> str | None:
    return next(
        (path for path in _ancestors(directory) if os.path.exists(os.path.join(path, ".git"))),
        None,
    )


def _find_marker(
    directory: str,
    home: str | None,
    matches: Callable[[str], bool],
    *,
    stop_at_checkout: bool = True,
) -> str | None:
    """The nearest matching marker, up to ``$HOME`` when ``directory`` is inside it.

    Outside it the walk stops at the checkout root, or at ``directory`` when
    there is no checkout, unless ``stop_at_checkout`` is off.
    """
    boundary = None
    if home and _is_within(directory, home):
        boundary = home
    elif home and stop_at_checkout:
        boundary = _checkout_root(directory) or directory
    for current in _ancestors(directory):
        marker = os.path.join(current, MARKER_FILENAME)
        if os.path.isfile(marker) and matches(marker):
            return marker
        if current == boundary:
            return None
    return None


def _read_marker(path: str) -> str | None:
    try:
        with open(path, "rb") as file:
            return file.read().decode("utf-8")
    except (OSError, UnicodeDecodeError):
        return None


def _refuse_server_profile(directory: str, home: str | None) -> None:
    """Refuse a directory whose marker sends its capture to a named server.

    The plugin knows one server, and that marker says this repository belongs
    on another. A marker that cannot be read may say the same.
    """

    def selects_server(path: str) -> bool:
        try:
            with open(path, "rb") as file:
                return _selects_server(file.read().decode("utf-8", errors="replace"))
        except OSError:
            return True

    marker = _find_marker(directory, home, selects_server, stop_at_checkout=False)
    if marker:
        raise RoutingRefused(
            f"{marker} selects a server profile (or cannot be read), which this plugin "
            "does not support"
        )


# -- home routes ------------------------------------------------------------


@dataclass
class _Fields:
    """The routing keys one marker, or one home route, contributes."""

    workspace: str | None = None
    project: str | None = None
    project_strategy: str | None = None
    identity: str | None = None
    identity_style: str | None = None
    #: The wire value: a JSON array, or ``invalid`` for a malformed one.
    aliases: str | None = None
    #: ``identity`` or ``path`` when a home route chose the project.
    route: str | None = None

    @classmethod
    def from_text(cls, text: str) -> _Fields:
        try:
            aliases = _wire_aliases(parse_marker_aliases(text))
        except ValueError:
            aliases = "invalid"
        return cls(
            workspace=_quoted_key(text, "workspace"),
            project=_quoted_key(text, "project"),
            project_strategy=_quoted_key(text, "project_strategy"),
            identity=_quoted_key(text, "identity"),
            identity_style=_quoted_key(text, "identity_style"),
            aliases=aliases,
        )


def _wire_aliases(aliases: list[str] | None) -> str | None:
    return json.dumps(aliases, separators=(",", ":")) if aliases else None


# Native PathSelector folds only ASCII on Windows. Unicode lowercasing
# would also collapse distinct routes such as Équipe and équipe.
_ASCII_LOWER = str.maketrans(ascii_uppercase, ascii_lowercase)
_Selector = tuple[str, tuple[str, ...]]


def _absolute_selector(raw: str) -> _Selector:
    if raw.startswith("\\\\?\\"):
        raw = raw[4:]
        if raw[:4].upper() == "UNC\\":
            raw = "\\\\" + raw[4:]
    value = raw.replace("\\", "/")
    if value.startswith("//"):
        parts = [part for part in value.split("/") if part]
        if len(parts) < 2:
            raise InvalidHomeRoutes
        root, rest = f"unc:{parts[0]}/{parts[1]}".translate(_ASCII_LOWER), parts[2:]
    elif re.match(r"[A-Za-z]:/", value):
        root, rest = f"drive:{value[0]}".lower(), value[3:].split("/")
    elif value.startswith("/"):
        root, rest = "posix", value.split("/")
    else:
        raise InvalidHomeRoutes
    components: list[str] = []
    for part in rest:
        if part == "..":
            del components[-1:]
        elif part not in ("", "."):
            components.append(part if root == "posix" else part.translate(_ASCII_LOWER))
    if not components:
        raise InvalidHomeRoutes
    return root, tuple(components)


def _path_selector(raw: str, home: str) -> _Selector:
    if not raw.startswith("~/"):
        return _absolute_selector(raw)
    depth = 0
    for part in raw[2:].replace("\\", "/").split("/"):
        if part == "..":
            depth -= 1
        elif part not in ("", "."):
            depth += 1
        if depth < 0:
            raise InvalidHomeRoutes
    home_root = home.rstrip("/\\")
    return _absolute_selector(f"{home_root}/{raw[2:]}")


def _route_string(raw: str | None) -> str:
    match = re.fullmatch(r'"([^"\\]+)"', raw or "")
    if not match or len(match[1].encode()) > MAX_ROUTE_VALUE_BYTES:
        raise InvalidHomeRoutes
    return match[1]


def _finish_route(kind: str, raw: dict[str, str]) -> _Fields:
    workspace = _route_string(raw.get("route_workspace"))
    project = _route_string(raw.get("route_project"))
    if not all(re.fullmatch(r"[a-z0-9][a-z0-9._-]*", name) for name in (workspace, project)):
        raise InvalidHomeRoutes
    style = None
    if "route_identity_style" in raw:
        style = identity_style(_route_string(raw["route_identity_style"]))
        if style is None:
            raise InvalidHomeRoutes
    aliases = None
    if "route_aliases" in raw:
        if len(raw["route_aliases"].encode()) > MAX_ROUTE_VALUE_BYTES:
            raise InvalidHomeRoutes
        try:
            aliases = _wire_aliases(parse_marker_aliases(f"aliases = {raw['route_aliases']}"))
        except ValueError:
            raise InvalidHomeRoutes from None
    return _Fields(
        workspace=workspace, project=project, identity_style=style, aliases=aliases, route=kind
    )


_ROUTE_SYNTAX = re.compile(r"\[routes|routes\.|routes\s*=")
_ROUTE_HEADER = re.compile(r'\[routes\.(identity|path)\."([^"\\]*)"\]')
_ROUTE_FIELD = re.compile(
    r"(route_workspace|route_project|route_identity_style|route_aliases)\s*=\s*(.*)"
)
_ROOT_ROUTING_KEY = re.compile(
    r"(?:workspace|project|project_strategy|drop_subagent_captures|identity|identity_style"
    r"|server)\s*=\s*(.*)"
)
_IDENTITY_SELECTOR = re.compile(r"(?![.])[a-z0-9.-]+(?<![.])(?:/[a-z0-9._-]+)+")


def _parse_home_routes(text: str, home: str) -> list[tuple[str, str | _Selector, _Fields]]:
    """Every route in the home marker. One malformed entry refuses the file."""
    lines = [line.strip() for line in _lines(text.removeprefix("\ufeff"))]
    if not any(_ROUTE_SYNTAX.match(line) or line.startswith("route_") for line in lines):
        return []
    entries: list[tuple[str, str, dict[str, str]]] = []
    current: dict[str, str] | None = None
    for line in lines:
        if header := _ROUTE_HEADER.fullmatch(line):
            current = {}
            entries.append((header[1], header[2], current))
        elif _ROUTE_SYNTAX.match(line):
            raise InvalidHomeRoutes
        elif line.startswith("["):
            current = None
        elif not line or line.startswith("#"):
            continue
        elif current is None:
            root_key = _ROOT_ROUTING_KEY.fullmatch(line)
            if line.startswith("route_") or (
                root_key and not re.fullmatch(r'"[^"]*"', root_key[1])
            ):
                raise InvalidHomeRoutes
        else:
            assignment = _ROUTE_FIELD.fullmatch(line)
            if not assignment or assignment[1] in current:
                raise InvalidHomeRoutes
            current[assignment[1]] = assignment[2]

    if len(entries) > MAX_HOME_ROUTES or len({raw for _, raw, _ in entries}) != len(entries):
        raise InvalidHomeRoutes
    routes: list[tuple[str, str | _Selector, _Fields]] = []
    for kind, raw, fields in entries:
        if (
            not raw
            or len(raw.encode()) > MAX_ROUTE_SELECTOR_BYTES
            or re.search(r"[\x00-\x1f\x7f-\x9f]", raw)
        ):
            raise InvalidHomeRoutes
        route = _finish_route(kind, fields)
        selector: str | _Selector = raw
        if kind == "path":
            selector = _path_selector(raw, home)
        elif not _IDENTITY_SELECTOR.fullmatch(raw):
            raise InvalidHomeRoutes
        if any(selector == seen for _, seen, _ in routes):
            raise InvalidHomeRoutes
        routes.append((kind, selector, route))
    return routes


def select_home_route(
    text: str, directory: str, home: str, remote_identity: str | None
) -> _Fields | None:
    """The home route for a checkout: its exact identity, else the longest path."""
    routes = _parse_home_routes(text, home)
    if not routes:
        return None
    if remote_identity:
        for kind, selector, route in routes:
            if kind == "identity" and selector == remote_identity:
                return route
    root, components = _absolute_selector(directory)
    best: tuple[int, _Fields] | None = None
    for kind, selector, route in routes:
        if kind != "path":
            continue
        route_root, route_components = selector
        size = len(route_components)
        if (
            route_root == root
            and components[:size] == route_components
            and (best is None or size > best[0])
        ):
            best = (size, route)
    return best[1] if best else None


def _read_home_marker(home: str) -> str | None:
    try:
        with open(os.path.join(home, MARKER_FILENAME), "rb") as file:
            data = file.read(MAX_HOME_ROUTE_FILE_BYTES + 1)
    except FileNotFoundError:
        return None
    except OSError:
        raise InvalidHomeRoutes from None
    if len(data) > MAX_HOME_ROUTE_FILE_BYTES:
        raise InvalidHomeRoutes
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        raise InvalidHomeRoutes from None


# -- git --------------------------------------------------------------------


class _Git:
    """Bounded, read-only ``git`` queries about one directory.

    ``git`` reads worktrees, submodules, includes and ``insteadOf`` rewrites
    the way the native client's libgit2 does. No query here runs a hook, a
    remote helper or a shell. The environment's ``GIT_*`` overrides are
    dropped, as libgit2 ignores them.
    """

    def __init__(self, directory: str) -> None:
        self.directory = directory
        self._remote_identity: str | None = None
        self._remote_read = False

    def _run(self, *args: str) -> subprocess.CompletedProcess[bytes] | None:
        if not os.path.isdir(self.directory):
            return None
        executable = shutil.which("git")
        problem = "git was not found on PATH"
        # Windows searches the current directory first, which may be a checkout.
        if executable and os.path.dirname(os.path.abspath(executable)) not in (
            self.directory,
            os.path.abspath(os.curdir),
        ):
            env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
            try:
                done = subprocess.run(
                    [executable, "-C", self.directory, *args],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                    env=env,
                    timeout=GIT_TIMEOUT_SECONDS,
                    check=False,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                )
            except subprocess.TimeoutExpired:
                problem = f"git did not answer within {GIT_TIMEOUT_SECONDS:g} seconds"
            except OSError as exc:
                problem = f"git could not run ({exc.strerror})"
            else:
                if done.returncode != 128:
                    return done
                problem = "git refused to read it"
        # Outside a checkout there is nothing to misname.
        if _checkout_root(self.directory):
            log.warning(
                "ai-memory: cannot read the git remote of %s: %s. This session may be stored "
                "under the folder name instead of the repository's project",
                self.directory,
                problem,
            )
        return None

    def remote_identity(self) -> str | None:
        """The normalised ``upstream`` remote, else ``origin``."""
        if not self._remote_read:
            self._remote_read = True
            self._remote_identity = self._read_remote_identity()
        return self._remote_identity

    def _read_remote_identity(self) -> str | None:
        # Not `remote get-url`: before git 2.30 a missing remote exits 128, the
        # same as a checkout git refuses to read.
        done = self._run("remote", "-v")
        listing = done.stdout.decode("utf-8", errors="replace") if done else ""
        for remote in ("upstream", "origin"):
            url = re.search(rf"^{remote}\t(.*) \(fetch\)", listing, re.MULTILINE)
            identity = normalize_remote_url(url[1]) if url else None
            if identity:
                return identity
        return None

    def main_repository_name(self) -> str | None:
        """The main checkout's folder name, shared by its linked worktrees."""
        done = self._run(
            "rev-parse", "--is-bare-repository", "--path-format=absolute", "--git-common-dir"
        )
        if done is None or done.returncode != 0:
            return None
        bare, _, common_dir = done.stdout.decode("utf-8", errors="replace").partition("\n")
        if bare.strip() != "false" or not common_dir.strip():
            return None
        return os.path.basename(os.path.dirname(common_dir.rstrip("\r\n"))) or None


# -- resolution -------------------------------------------------------------


@dataclass(frozen=True)
class Scope:
    """Where one session's memory lives."""

    #: Names the read API looks up.
    workspace: str
    project: str
    #: What each ``/hook`` request carries, as the native client sends it.
    capture_params: dict[str, str] = field(default_factory=dict)


def home_directory() -> str | None:
    home = os.environ.get("AI_MEMORY_HOME") or os.path.expanduser("~")
    return os.path.abspath(home) if home and home != "~" else None


def _routing_fields(directory: str, home: str | None, git: _Git) -> _Fields:
    home_marker = os.path.join(home, MARKER_FILENAME) if home else None

    def ends_walk(path: str) -> bool:
        return path == home_marker or _declares_settings(_read_marker(path) or "")

    marker = _find_marker(directory, home, ends_walk)
    if marker and marker != home_marker:
        text = _read_marker(marker)
        return _Fields.from_text(text) if text is not None else _Fields()
    text = _read_home_marker(home) if home else None
    if home is None or text is None:
        return _Fields()
    route = select_home_route(text, directory, home, git.remote_identity())
    return route or _Fields.from_text(text)


def resolve_scope(
    directory: str,
    *,
    workspace: str | None = None,
    project: str | None = None,
    home: str | None = None,
) -> Scope:
    """Resolve the project for ``directory`` as the native hooks do.

    ``workspace`` and ``project`` are the operator's explicit settings and win
    over everything found on disk. Raises :class:`RoutingRefused` when a
    marker's routing cannot be honoured.
    """
    directory = os.path.abspath(directory)
    home = os.path.abspath(home) if home else home_directory()
    _refuse_server_profile(directory, home)
    git = _Git(directory)
    fields = _routing_fields(directory, home, git)
    read_workspace = workspace or fields.workspace or DEFAULT_WORKSPACE
    if project:
        # The project override wins without any repository identity. Keep cwd
        # on every capture: after a switch the first event can be a prompt.
        return Scope(
            read_workspace,
            project,
            {"cwd": directory, "workspace": read_workspace, "project": project},
        )

    declared = fields.project
    source = "marker" if declared else None
    aliases = fields.aliases
    explicit_identity = (fields.identity or "").strip().lower()
    named = explicit_identity or (declared or "").strip()
    # A name someone wrote down outranks the remote, so git is not asked then.
    identity = git.remote_identity() if fields.route or aliases or not named else None
    if aliases and not identity:
        aliases = None if fields.route else "invalid"
    elif aliases and not declared:
        aliases = "invalid"

    params = {"cwd": directory}
    folder = os.path.basename(directory)
    if not declared and fields.project_strategy in ("repo-root", "repo_root"):
        declared = git.main_repository_name()
        source = "repo-root" if declared else None
    if workspace or fields.workspace:
        params["workspace"] = read_workspace
    if declared and source:
        params["project"] = declared
        params["project_src"] = source
    if fields.project_strategy:
        params["project_strategy"] = fields.project_strategy
    style = identity_style(fields.identity_style) or "path"
    if identity:
        params |= {"identity": identity, "identity_src": "git_remote", "identity_style": style}
    elif explicit_identity and not fields.aliases:
        params |= {"identity": explicit_identity, "identity_src": "explicit"}
    if aliases:
        params["aliases"] = aliases

    if source == "marker" and declared:
        name = declared
    elif identity and not explicit_identity and style == "path" and _accepted_remote(identity):
        name = path_style_name(identity)
    else:
        name = declared or folder
    if not name:
        # A filesystem root names nothing; say so rather than let the server guess.
        name = DEFAULT_PROJECT
        params |= {"workspace": read_workspace, "project": name}
    return Scope(read_workspace, name, params)


# -- session directory ------------------------------------------------------


def session_directory(
    cwd: str | None, *, hermes_home: str | None = None, profile: str | None = None
) -> str:
    """The directory a Hermes session works in, chosen as the native hook does.

    Hermes passes ``cwd`` only for a session opened in a directory. Otherwise
    ``TERMINAL_CWD`` names it, but a gateway process holds the default
    profile's value, so another profile routes by a marker in its own Hermes
    home. See ``hermes_terminal_cwd`` in
    ``crates/ai-memory-cli/src/commands/hook.rs`` and
    https://github.com/NousResearch/hermes-agent/blob/v1.0.8/agent/runtime_cwd.py
    """
    if cwd:
        return cwd
    in_gateway = os.environ.get("_HERMES_GATEWAY") == "1"
    terminal_cwd = os.environ.get("TERMINAL_CWD", "")
    if (
        (not in_gateway or profile == "default")
        and os.path.isabs(terminal_cwd)
        and os.path.isdir(terminal_cwd)
    ):
        return terminal_cwd
    if (
        in_gateway
        and profile not in (None, "", "default")
        and hermes_home
        and os.path.isfile(os.path.join(hermes_home, MARKER_FILENAME))
    ):
        return hermes_home
    try:
        return os.getcwd()
    except OSError:
        return os.path.abspath(os.sep)
