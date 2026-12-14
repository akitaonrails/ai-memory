"""Hermes ``MemoryProvider`` adapter over :class:`AiMemoryClient`.

Each Hermes hook maps to one public ai-memory surface (see the design doc).
Recall and the brief are read-only GETs; capture is fire-and-forget on a
context thread so ``sync_turn`` stays non-blocking. Every path fails soft: a
server that is down degrades recall to empty and drops capture, never raising
into Hermes's turn loop.
"""

from __future__ import annotations

import logging
from typing import Any

from .client import AiMemoryClient
from .config import get_config_schema, resolve_settings

log = logging.getLogger("ai_memory_hermes")

try:  # inside a Hermes runtime
    from agent.memory_provider import MemoryProvider, spawn_context_thread
except ImportError:  # standalone (tests, linting, discovery)
    MemoryProvider = object  # type: ignore[assignment,misc]

    def spawn_context_thread(fn: Any, name: str | None = None) -> None:  # noqa: ARG001
        fn()


#: Upper bound on a recall block injected into a prompt. Well under Hermes's
#: prefetch spill ceiling while keeping the prompt lean.
RECALL_MAX_CHARS = 8000


class AiMemoryProvider(MemoryProvider):  # type: ignore[misc,valid-type]
    """Store a Hermes session's memory in a remote ai-memory server over HTTP."""

    def __init__(self) -> None:
        self._client: AiMemoryClient | None = None
        self._session_id: str | None = None

    @property
    def name(self) -> str:
        return "ai-memory"

    def is_available(self) -> bool:
        """Runs at init with no network: available when a server URL is set."""
        settings = resolve_settings()
        return settings.enabled

    def get_config_schema(self) -> list[dict[str, Any]]:
        return get_config_schema()

    def save_config(self, values: dict[str, Any], hermes_home: str) -> None:  # noqa: ARG002
        """No-op: every field is backed by an env var kept in Hermes's .env."""

    def initialize(self, session_id: str, **kwargs: Any) -> None:
        self._session_id = session_id
        settings = resolve_settings(cwd=kwargs.get("cwd"))
        if not settings.enabled:
            log.warning("ai-memory: no server URL configured; provider inactive")
            self._client = None
            return
        self._client = AiMemoryClient(
            settings.server_url,
            token=settings.token,
            workspace=settings.workspace,
            project=settings.project,
        )
        # Register the session so recall, handoff and briefing are scoped to it.
        self._capture("session-start", {"cwd": kwargs.get("cwd")})

    # -- recall + brief -----------------------------------------------------

    def system_prompt_block(self) -> str:
        if not self._client:
            return ""
        return _render_brief(self._client.briefing())

    def prefetch(self, query: str, *, session_id: str = "") -> str:  # noqa: ARG002
        if not self._client:
            return ""
        return self._client.recall_text(query, max_chars=RECALL_MAX_CHARS)

    def queue_prefetch(self, query: str, *, session_id: str = "") -> None:  # noqa: ARG002
        if not self._client:
            return
        # Best-effort warm of the next turn's recall; discard the result.
        spawn_context_thread(
            lambda: self._client and self._client.search(query),
            name="ai-memory-prefetch",
        )

    # -- capture ------------------------------------------------------------

    def sync_turn(
        self,
        user: str,
        assistant: str,  # noqa: ARG002
        *,
        session_id: str = "",  # noqa: ARG002
        messages: Any = None,  # noqa: ARG002
    ) -> None:
        """Capture the turn's user prompt, non-blocking.

        ai-memory captures user prompts and reconstructs the rest during
        consolidation, so the assistant text is not sent as its own event, the
        same shape as a natively captured session.
        """
        if not self._client or not (user or "").strip():
            return
        spawn_context_thread(
            lambda: self._capture("user-prompt", {"prompt": user}),
            name="ai-memory-sync-turn",
        )

    def on_session_end(self, messages: Any = None) -> None:  # noqa: ARG002
        if not self._client:
            return
        self._capture("session-end", {})

    def shutdown(self) -> None:
        if self._client:
            self._client.close()
            self._client = None

    # -- internals ----------------------------------------------------------

    def _capture(self, event: str, body: dict[str, Any]) -> bool:
        if not self._client:
            return False
        return self._client.capture(event, session_id=self._session_id, body=body)


def _render_brief(briefing: dict[str, Any]) -> str:
    """Compose a short system-prompt section from a briefing snapshot."""
    if not briefing:
        return ""
    lines: list[str] = []
    pending_handoff = int(briefing.get("pending_handoff_count") or 0)
    pending_mail = int(briefing.get("pending_message_count") or 0)
    if pending_handoff:
        lines.append(f"You have {pending_handoff} pending ai-memory handoff(s).")
    if pending_mail:
        lines.append(f"You have {pending_mail} pending ai-memory message(s).")
    for label, key in (("Rules", "rules"), ("Recent pages", "recent_pages")):
        items = briefing.get(key) or []
        names = [_entry_label(item) for item in items]
        names = [name for name in names if name]
        if names:
            lines.append(f"{label}: {', '.join(names)}.")
    if not lines:
        return ""
    return "ai-memory context:\n" + "\n".join(lines)


def _entry_label(item: Any) -> str:
    if isinstance(item, dict):
        return str(item.get("title") or item.get("path") or "").strip()
    return str(item or "").strip()
