"""Configuration schema and settings lookup for the plugin.

``get_config_schema()`` feeds Hermes's ``hermes memory setup`` wizard. The token
is a secret written to Hermes's ``.env``; everything else is plain config.
"""

from __future__ import annotations

import os
from dataclasses import dataclass
from typing import Any

#: Environment variable the server bearer is read from (written by `setup`).
TOKEN_ENV = "AI_MEMORY_AUTH_TOKEN"


def get_config_schema() -> list[dict[str, Any]]:
    """Fields `hermes memory setup` prompts for. Kept minimal on purpose."""
    return [
        {
            "key": "server_url",
            "env_var": "AI_MEMORY_SERVER_URL",
            "description": "ai-memory server URL, e.g. http://ai-memory:49374",
            "url": True,
            "required": True,
        },
        {
            "key": "token",
            "env_var": TOKEN_ENV,
            "description": "Server bearer token (leave blank for a loopback server with no auth)",
            "secret": True,
            "required": False,
        },
        {
            "key": "workspace",
            "env_var": "AI_MEMORY_WORKSPACE",
            "description": "Workspace name (optional; defaults to .ai-memory.toml, then 'default')",
            "required": False,
        },
        {
            "key": "project",
            "env_var": "AI_MEMORY_PROJECT",
            "description": (
                "Project name (optional; defaults to .ai-memory.toml, then the git remote, "
                "then the folder name)"
            ),
            "required": False,
        },
    ]


@dataclass
class Settings:
    """What the operator configured. An unset name is resolved per session."""

    server_url: str
    token: str | None
    workspace: str | None
    project: str | None

    @property
    def enabled(self) -> bool:
        return bool(self.server_url)


def resolve_settings(
    config: dict[str, Any] | None = None,
    *,
    env: dict[str, str] | None = None,
) -> Settings:
    """Resolve settings from saved config, then environment.

    Precedence for each field is saved config value, then the matching env var.
    The token is read only from the environment (Hermes keeps secrets in
    ``.env``). ``workspace`` and ``project`` stay ``None`` when nobody set them;
    :func:`ai_memory_hermes.scope.resolve_scope` then finds the names.
    """
    config = config or {}
    env = env if env is not None else dict(os.environ)

    def pick(key: str, env_key: str) -> str | None:
        value = config.get(key)
        if value:
            return str(value)
        value = env.get(env_key)
        return str(value) if value else None

    server_url = pick("server_url", "AI_MEMORY_SERVER_URL") or ""
    token = env.get(TOKEN_ENV) or (str(config["token"]) if config.get("token") else None)

    return Settings(
        server_url=server_url.rstrip("/"),
        token=token,
        workspace=pick("workspace", "AI_MEMORY_WORKSPACE"),
        project=pick("project", "AI_MEMORY_PROJECT"),
    )
