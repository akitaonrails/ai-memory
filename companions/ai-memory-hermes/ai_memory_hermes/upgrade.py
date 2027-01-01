"""Find sessions stored under the project name earlier plugin builds used.

Before the plugin resolved projects like the native hooks, it named one after
the session's folder, always in the ``default`` workspace unless configured
otherwise. The server renames such a project itself when the repository's first
native-style capture claims it. What is left is reported here with the command
that repairs it. Nothing is moved: that is the operator's decision.
"""

from __future__ import annotations

import os
import shlex

from .client import AiMemoryClient
from .scope import DEFAULT_PROJECT, DEFAULT_WORKSPACE, _accepted_remote, path_style_name


def _name_arg(option: str, name: str) -> str:
    # Shell quoting keeps a name together, but the CLI still treats a leading
    # dash as another option unless the name is joined to its flag.
    separator = "=" if name.startswith("-") else " "
    return f"{option}{separator}{shlex.quote(name)}"


def split_notice(
    client: AiMemoryClient,
    *,
    cwd: str | None,
    workspace: str | None,
    project: str | None,
) -> str | None:
    """The message for a session whose history sits under the old name.

    ``cwd`` is what Hermes passed, ``workspace`` and ``project`` the operator's
    explicit settings: the inputs the old rule used. ``None`` when there is
    nothing to repair.
    """
    if project:
        old_project = project
    else:
        old_project = (os.path.basename(cwd.rstrip("/\\")) if cwd else "") or DEFAULT_PROJECT
    old_workspace = workspace or DEFAULT_WORKSPACE
    new_workspace, new_project = client.workspace, client.project
    if (old_workspace, old_project) == (new_workspace, new_project):
        return None
    project_ids = {
        row["project_name"]: row.get("project_id")
        for row in client.projects(old_workspace)
        if isinstance(row.get("project_name"), str)
    }
    old_id = project_ids.get(old_project)
    if not old_id:
        return None

    # /hook can return 202 before the server renames the folder project in
    # place. Its old name still lists the same sessions through an alias.
    # Only suggest a merge into the Git name once both projects exist.
    params = client.capture_params
    identity = params.get("identity")
    new_id = project_ids.get(new_project)
    if (
        old_workspace == new_workspace
        and params.get("identity_src") == "git_remote"
        and params.get("identity_style") == "path"
        and identity
        and path_style_name(identity) == new_project
        and (not new_id or new_id == old_id)
    ):
        return None
    if not client.has_hermes_sessions(old_workspace, old_project, cwd):
        return None

    old_id = shlex.quote(str(old_id))
    commands = []
    if old_workspace != new_workspace:
        move = f"--project-id {old_id} {_name_arg('--to-workspace', new_workspace)} --confirm"
        # Any project with the source name blocks a lossless move (#1713).
        # The session-start capture may not have registered the target yet.
        destination = client.projects(new_workspace)
        taken = {str(row.get("project_name")) for row in destination}
        taken.add(new_project)
        # move-project resolves both Git keys, even though /projects lists
        # only the stored name. Reserve the target's legacy basename too
        # (github.com/acme/api is addressable as both acme-api and api).
        if params.get("identity_src") == "git_remote" and identity and _accepted_remote(identity):
            taken.add(path_style_name(identity))
            taken.add(path_style_name(identity.rsplit("/", 1)[-1]))
        # A different repository may own the source name as an alias.
        # Only check it for an actual split into a nonempty workspace.
        if old_project in taken or (
            destination and client._resolves_project(new_workspace, old_project)
        ):
            taken.update(project_ids)
            temporary = f"{old_project}-hermes-old"
            suffix = 2
            while temporary in taken:
                temporary = f"{old_project}-hermes-old-{suffix}"
                suffix += 1
            commands.append(
                f"ai-memory rename-project {_name_arg('--workspace', old_workspace)} "
                f"--project-id {old_id} {_name_arg('--to', temporary)}"
            )
        commands.append(
            f"ai-memory move-project {_name_arg('--from-workspace', old_workspace)} {move}"
        )
    commands.append(
        f"ai-memory merge-project {_name_arg('--workspace', new_workspace)} "
        f"--from-project-id {old_id} {_name_arg('--into', new_project)} --confirm"
    )
    whose = "for this directory" if cwd else "that had no directory"
    listing = "\n".join(f"  {command}" for command in commands)
    return (
        f"ai-memory: earlier Hermes sessions {whose} are in project "
        f"{old_workspace}/{old_project}. New ones go to {new_workspace}/{new_project}, "
        f"the project other agents use here, and recall no longer reads the old one. "
        f"To bring all of {old_workspace}/{old_project} over without losing history, "
        f"close its sessions and run:\n{listing}\n"
        f"To keep using it instead, set AI_MEMORY_WORKSPACE={shlex.quote(old_workspace)} "
        f"and AI_MEMORY_PROJECT={shlex.quote(old_project)}."
    )
