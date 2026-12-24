"""Tests see the shipped files only, never the config or cache of whoever runs them."""

import pytest

from gamehail import gamemodules


@pytest.fixture(autouse=True)
def no_personal_files(tmp_path_factory, monkeypatch):
    home = tmp_path_factory.mktemp("home")
    monkeypatch.setattr(gamemodules, "user_dir", lambda: home / "games")
    monkeypatch.setenv("XDG_CACHE_HOME", str(home / "cache"))
