from ai_memory_hermes.config import get_config_schema, resolve_settings


def test_schema_declares_required_server_url_and_secret_token():
    schema = {field["key"]: field for field in get_config_schema()}
    assert schema["server_url"]["required"] is True
    assert schema["server_url"]["url"] is True
    assert schema["token"]["secret"] is True
    assert schema["token"]["required"] is False
    # Every field is env-backed so Hermes can write it to .env.
    assert all(field.get("env_var") for field in get_config_schema())


def test_config_value_wins_over_env():
    settings = resolve_settings(
        {"server_url": "http://cfg:49374", "workspace": "ws", "project": "proj"},
        env={"AI_MEMORY_SERVER_URL": "http://env:1", "AI_MEMORY_PROJECT": "env-project"},
    )
    assert settings.server_url == "http://cfg:49374"
    assert settings.workspace == "ws"
    assert settings.project == "proj"
    assert settings.enabled is True


def test_env_fallback_and_trailing_slash_stripped():
    settings = resolve_settings(
        {},
        env={"AI_MEMORY_SERVER_URL": "http://env:49374/", "AI_MEMORY_PROJECT": "env-project"},
    )
    assert settings.server_url == "http://env:49374"
    assert settings.project == "env-project"
    # An unset name is not a default yet: the session's directory decides it.
    assert settings.workspace is None


def test_token_read_only_from_env():
    settings = resolve_settings(
        {"server_url": "http://x", "token": "from-config"},
        env={"AI_MEMORY_AUTH_TOKEN": "from-env"},
    )
    # Env token wins; config token is a fallback only.
    assert settings.token == "from-env"


def test_disabled_without_server_url():
    settings = resolve_settings({}, env={})
    assert settings.enabled is False
