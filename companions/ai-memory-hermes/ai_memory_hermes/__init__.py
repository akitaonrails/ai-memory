"""First-party Hermes memory-provider plugin for ai-memory.

Stores a Hermes session's memory in a remote ai-memory server over HTTP, so a
containerized Hermes needs no co-located ai-memory binary. See
``docs/design-hermes-memory-provider-plugin.md`` in the ai-memory repository.
"""

from __future__ import annotations

from typing import Any

from .client import AiMemoryClient
from .config import get_config_schema, resolve_settings
from .provider import AiMemoryProvider

__all__ = [
    "AiMemoryClient",
    "AiMemoryProvider",
    "get_config_schema",
    "register",
    "resolve_settings",
]


def register(ctx: Any) -> None:
    """Hermes entry point: register the memory provider.

    A fresh instance per call, as Hermes requires for profile isolation.
    """
    ctx.register_memory_provider(AiMemoryProvider())
