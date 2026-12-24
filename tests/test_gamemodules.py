"""Game modules: discovery, precedence, detection and what they reconfigure."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from gamehail import gamemodules


def write(directory: Path, name: str, body: str) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{name}.toml"
    path.write_text(body)
    return path


def test_bundled_modules_load():
    modules = gamemodules.discover()
    assert "star-citizen" in modules and "generic" in modules
    sc = modules["star-citizen"]
    assert "StarCitizen.exe" in sc.detect
    assert "mcp__starorg-codex" in sc.allowed_tools
    assert "Laranite" in sc.vocabulary
    assert not sc.mcp and not sc.mcp_config     # where the server runs is the user's to say


def test_user_module_overrides_a_bundled_one(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "star-citizen", '''
[game]
id = "star-citizen"
name = "Star Citizen (mine)"
detect = ["StarCitizen.exe"]
''')
    assert gamemodules.discover()["star-citizen"].name == "Star Citizen (mine)"


def test_detection_matches_a_running_process(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "othergame", '''
[game]
id = "othergame"
name = "Other Game"
detect = ["OtherGame.exe"]
''')
    modules = gamemodules.discover()
    found = gamemodules.detect(modules, processes=["bash", "OtherGame.exe", "kwin_wayland"])
    assert found is not None and found.id == "othergame"
    assert gamemodules.detect(modules, processes=["bash"]) is None


def test_resolve_prefers_the_override_then_detection_then_default(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    monkeypatch.setattr(gamemodules, "running_processes", lambda: ["StarCitizen.exe"])
    assert gamemodules.resolve("generic", True, "generic").id == "generic"
    assert gamemodules.resolve("generic", True, None).id == "star-citizen"
    assert gamemodules.resolve("generic", False, None).id == "generic"


def test_inline_mcp_becomes_a_real_mcp_json(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    monkeypatch.setenv("HOME", "/home/tester")
    write(tmp_path, "withmcp", '''
[game]
id = "withmcp"
name = "With MCP"

[mcp.thing]
command = "node"
args = ["$HOME/src/thing/index.js"]
''')
    module = gamemodules.discover()["withmcp"]
    path = module.mcp_config_path(tmp_path / "work")
    data = json.loads(path.read_text())
    assert data["mcpServers"]["thing"]["args"] == ["/home/tester/src/thing/index.js"]


def test_a_broken_module_is_skipped_not_fatal(tmp_path, monkeypatch, caplog):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "broken", "this is not toml {{{")
    modules = gamemodules.discover()
    assert "broken" not in modules
    assert "generic" in modules, "one bad file must not hide the good ones"


def test_switching_module_reconfigures_the_pipeline(tmp_path, monkeypatch):
    from gamehail.config import Config
    from gamehail.pipeline import Pipeline

    monkeypatch.setattr(gamemodules, "running_processes", lambda: [])
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path / "games")
    (tmp_path / "games").mkdir()
    write(tmp_path / "games", "star-citizen", '[mcp.starorg-codex]\nurl = "https://x.example/"\n')
    cfg = Config(work_dir=tmp_path)
    cfg.games.default = "generic"
    pipe = Pipeline(cfg)
    try:
        assert pipe.module.id == "generic"
        assert cfg.stt.vocabulary == []

        pipe.apply_module(gamemodules.discover()["star-citizen"])
        assert cfg.backend.allowed_tools == ["Read", "mcp__starorg-codex"]
        assert "Laranite" in cfg.stt.vocabulary
        assert cfg.backend.mcp_config and cfg.backend.mcp_config.exists()
        assert "Star Citizen" in cfg.backend.system_prompt
    finally:
        pipe.close()


def test_user_module_merges_onto_bundled_one_instead_of_replacing_it(tmp_path, monkeypatch):
    """The whole reason to split vocabulary_static from vocabulary_generated is that it
    survives an update - that breaks the moment adding [mcp.*] in the user file requires
    duplicating (and thus forking) the bundled system_prompt and vocabulary."""
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "star-citizen", '''
[mcp.starorg-codex]
type = "http"
url = "https://gateway.example/servers/starorg-codex/mcp/"
''')
    sc = gamemodules.discover()["star-citizen"]
    assert sc.mcp == {"starorg-codex": {"type": "http", "url": "https://gateway.example/servers/starorg-codex/mcp/"}}
    assert "Star Citizen" in sc.system_prompt      # inherited, not dropped
    assert "Laranite" in sc.vocabulary             # inherited, not dropped
    assert sc.detect == ["StarCitizen.exe", "RSI Launcher", "StarCitizen_Launcher"]


def test_user_module_can_override_a_bundled_field_while_keeping_others(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "star-citizen", '''
[game]
model = "opus"
''')
    sc = gamemodules.discover()["star-citizen"]
    assert sc.model == "opus"
    assert "Star Citizen" in sc.system_prompt


def test_user_mcp_server_is_added_alongside_a_bundled_one_not_instead_of_it(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    write(tmp_path, "hasmcp", '''
[game]
id = "hasmcp"

[mcp.first]
command = "one"
''')
    bundled_dir = tmp_path / "bundled"
    monkeypatch.setattr(gamemodules, "BUNDLED_DIR", bundled_dir)
    write(bundled_dir, "hasmcp", '''
[game]
id = "hasmcp"

[mcp.second]
command = "two"
''')
    sc = gamemodules.discover()["hasmcp"]
    assert set(sc.mcp) == {"first", "second"}


def test_http_mcp_server_passes_through_with_url_env_expansion(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "user_dir", lambda: tmp_path)
    monkeypatch.setenv("GATEWAY_HOST", "gateway.example")
    write(tmp_path, "gw", '''
[game]
id = "gw"

[mcp.thing]
type = "http"
url = "https://$GATEWAY_HOST/mcp/"
''')
    module = gamemodules.discover()["gw"]
    path = module.mcp_config_path(tmp_path / "work")
    data = json.loads(path.read_text())
    assert data["mcpServers"]["thing"] == {"type": "http", "url": "https://gateway.example/mcp/"}
