import os
import sys

import pytest

# Make the package importable without an editable install.
sys.path.insert(0, os.path.dirname(__file__))


@pytest.fixture(autouse=True)
def isolated_environment(tmp_path, monkeypatch):
    """No test reads the contributor's marker, Hermes or git configuration."""
    for name in list(os.environ):
        if name.startswith(("AI_MEMORY_", "GIT_")) and name != "AI_MEMORY_BIN":
            monkeypatch.delenv(name)
    for name in ("TERMINAL_CWD", "_HERMES_GATEWAY", "XDG_CONFIG_HOME"):
        monkeypatch.delenv(name, raising=False)
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))
    return home
