from ai_memory_hermes.provider import AiMemoryProvider, _render_brief


class FakeClient:
    """Records calls the provider makes, in place of a real HTTP client."""

    def __init__(self):
        self.captures = []
        self.searches = []
        self.closed = False
        self.briefing_value = {}
        self.recall_value = "recalled"

    def capture(self, event, *, session_id=None, body=None):
        self.captures.append((event, session_id, body))
        return True

    def search(self, query, *, limit=10):
        self.searches.append(query)
        return []

    def recall_text(self, query, *, limit=10, max_chars):
        self.searches.append(query)
        return self.recall_value

    def briefing(self, *, limit=5):
        return self.briefing_value

    def close(self):
        self.closed = True


def provider_with_fake():
    provider = AiMemoryProvider()
    fake = FakeClient()
    provider._client = fake
    provider._session_id = "sid-1"
    return provider, fake


def test_name_and_schema():
    provider = AiMemoryProvider()
    assert provider.name == "ai-memory"
    assert any(f["key"] == "server_url" for f in provider.get_config_schema())


def test_sync_turn_captures_user_prompt():
    provider, fake = provider_with_fake()
    provider.sync_turn("what is the deploy token?", "it is in Vault", session_id="sid-1")
    assert fake.captures == [("user-prompt", "sid-1", {"prompt": "what is the deploy token?"})]


def test_sync_turn_ignores_blank_user_text():
    provider, fake = provider_with_fake()
    provider.sync_turn("   ", "assistant reply")
    assert fake.captures == []


def test_session_end_captures():
    provider, fake = provider_with_fake()
    provider.on_session_end()
    assert fake.captures == [("session-end", "sid-1", {})]


def test_prefetch_returns_recall_text():
    provider, fake = provider_with_fake()
    assert provider.prefetch("staging") == "recalled"
    assert fake.searches == ["staging"]


def test_disabled_provider_is_silent():
    provider = AiMemoryProvider()  # no client
    assert provider.prefetch("x") == ""
    assert provider.system_prompt_block() == ""
    provider.sync_turn("hi", "there")  # no crash
    provider.on_session_end()
    provider.shutdown()


def test_shutdown_closes_client():
    provider, fake = provider_with_fake()
    provider.shutdown()
    assert fake.closed is True
    assert provider._client is None


def test_render_brief_composes_counts_and_rules():
    text = _render_brief(
        {
            "pending_handoff_count": 1,
            "pending_message_count": 0,
            "rules": [{"title": "Always branch", "path": "_rules/branch.md"}],
            "recent_pages": [{"path": "notes/x.md"}],
        }
    )
    assert "1 pending ai-memory handoff" in text
    assert "Always branch" in text
    assert "notes/x.md" in text
    assert "pending ai-memory message" not in text  # zero is omitted


def test_render_brief_empty_is_blank():
    assert _render_brief({}) == ""
    assert _render_brief({"rules": [], "recent_pages": [], "pending_handoff_count": 0}) == ""
