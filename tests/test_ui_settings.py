"""Settings window and tray menu: what is saved, and what they tell the user."""

from __future__ import annotations

import os
import time
import tomllib
from pathlib import Path
from queue import Queue
from types import SimpleNamespace

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtWidgets  # noqa: E402

from gamehail import config, gamemodules, kokoro, voices  # noqa: E402
from gamehail.capture import audio  # noqa: E402
from gamehail.engine_client import LocalEngine  # noqa: E402
from gamehail.overlay import Overlay  # noqa: E402
from gamehail.ui import settings as settings_mod  # noqa: E402
from gamehail.ui.app import Dispatcher  # noqa: E402
from gamehail.ui.settings import SettingsWindow, VoiceDownloader, voice_label  # noqa: E402
from gamehail.ui.tray import Tray  # noqa: E402

SINKS = {"openwave_personal_mix": "OpenWave Personal Mix",
         "openwave_chat_mix": "OpenWave Chat Mix"}
CONFIG = """
[backend]
model = "opus"
effort = "medium"
[stt]
input_device = "Unplugged Mic"
[tts]
voice_model = "/gone/af_nova.kokoro"
length_scale = 1.13
[overlay]
font_size = 9
opacity = 0.5
[games]
override = "star-citizen"
[[tts.channels]]
name = "me"
target = "my_own_sink"
volume = 0.29
[[tts.channels]]
name = "squad"
target = "openwave_chat_mix"
volume = 0.57
"""


@pytest.fixture
def cfg(monkeypatch, tmp_path):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "data"))
    monkeypatch.setattr(audio, "input_devices", lambda: ["Headset"])
    monkeypatch.setattr(settings_mod, "pipewire_sinks", lambda: SINKS)
    monkeypatch.setattr(gamemodules, "detect", lambda *a, **k: None)
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path / "work"}"\n' + CONFIG)
    yield config.load(path)
    app.processEvents()


def fake_pipeline(cfg, module=None):
    pipe = SimpleNamespace(
        cfg=cfg, _press_at={}, status=lambda: {
            "muted": not cfg.tts.enabled, "pinned": pipe.pinned, "routes": cfg.tts.routes,
            "channels": [c.name for c in cfg.tts.channels if c.enabled]},
        module=module, events=Queue(), recorder=SimpleNamespace(device=None), pinned=False,
        refresh_module=lambda force=False: None,
        speaker=SimpleNamespace(cfg=cfg.tts, cancel=lambda: None))
    if module:  # what Pipeline.apply_module does at startup
        cfg.backend.model = module.model or cfg.backend.model
        cfg.backend.effort = module.effort or cfg.backend.effort
    return pipe


def saved(cfg):
    return tomllib.loads(config.local_path_for(cfg.path).read_text())


def test_saving_untouched_settings_changes_nothing(cfg):
    """Including values this window cannot offer: a gone voice, an unplugged mic."""
    SettingsWindow(cfg).save()
    out = saved(cfg)
    assert out["stt"] == {"input_device": "Unplugged Mic"}
    assert out["tts"]["voice_model"] == "/gone/af_nova.kokoro"
    assert out["tts"]["length_scale"] == 1.13
    assert [(c["name"], c["target"], c["volume"]) for c in out["tts"]["channels"]] == [
        ("me", "my_own_sink", 0.29), ("squad", "openwave_chat_mix", 0.57)]
    assert out["backend"] == {"mode": "persistent", "model": "opus", "effort": "medium"}
    assert out["games"] == {"override": "star-citizen"}
    assert out["overlay"] == {"enabled": True, "corner": "top-right", "width": 620,
                              "font_size": 9, "opacity": 0.5, "hide_after_s": 20.0,
                              "card": True, "card_place": "under"}
    assert out["obs"] == {"enabled": False, "squad_only": False}


def test_every_key_is_still_written(cfg):
    SettingsWindow(cfg).save()
    out = saved(cfg)
    assert set(out) == {"stt", "tts", "backend", "screen", "hotkeys", "games", "overlay",
                        "obs"}
    assert set(out["tts"]) == {"enabled", "channels", "routes", "voice_model",
                               "length_scale", "peak"}
    assert set(out["tts"]["routes"]) == {"ask_voice", "ask_screen", "ask_broadcast"}
    assert set(out["tts"]["channels"][0]) == {"name", "target", "app_name", "volume",
                                              "enabled"}


def test_the_modules_effort_is_named_and_never_saved_as_the_users(cfg):
    module = gamemodules.discover()["star-citizen"]
    assert module.effort == "low"
    pipe = fake_pipeline(cfg, module)
    window = SettingsWindow(cfg, LocalEngine(pipe))
    assert window.effort.currentData() == "medium"  # the user's, not the module's
    assert not window.effort.isEnabled()
    assert 'effort "low"' in window.module_note.text()

    window.save()
    assert saved(cfg)["backend"]["effort"] == "medium"
    assert cfg.backend.effort == "low"  # and the running session keeps the module's

    window.game.setCurrentIndex(window.game.findData("minecraft"))
    assert window.effort.isEnabled()
    assert window.module_note.text() == ""


def test_overlay_settings_reach_the_running_overlay(cfg, monkeypatch):
    pipe = fake_pipeline(cfg)
    engine = LocalEngine(pipe)
    window = SettingsWindow(cfg, engine)
    overlay = Overlay(cfg.overlay)
    ui = Dispatcher(pipe.events, overlay, engine=engine, cfg=cfg)
    seen = []
    monkeypatch.setattr(overlay, "apply_config",
                        lambda corner_changed=False: seen.append(corner_changed))
    window.font_size.setValue(20)
    window.hide_after.setValue(0)
    window.save()
    assert cfg.overlay.font_size == 20 and cfg.overlay.hide_after_s == 0
    ui.drain()
    assert seen == [False]
    window.corner.setCurrentIndex(window.corner.findData("bottom-left"))
    window.save()
    ui.drain()
    assert seen == [False, True]


def test_changes_that_need_a_restart_say_so(cfg):
    window = SettingsWindow(cfg, LocalEngine(fake_pipeline(cfg)))
    window.save()
    assert window.status.text() == "Saved."
    window.overlay_enabled.setChecked(False)
    for _ in range(2):  # saving again does not make it any less pending
        window.save()
        assert "Restart gamehail" in window.status.text()
    # The overlay window still exists, so an answer can still be pinned on it.
    assert cfg.overlay.enabled is True
    assert saved(cfg)["overlay"]["enabled"] is False


def test_the_python_engine_has_no_pages_for_obs(cfg):
    window = SettingsWindow(cfg, LocalEngine(fake_pipeline(cfg)))
    assert window.obs_note.isHidden()
    window.obs_enabled.setChecked(True)
    assert "gamehaild" in window.obs_note.text()


def test_outputs_go_by_description_but_save_the_node_name(cfg):
    row = SettingsWindow(cfg).channel_rows[1]
    assert row.target.currentText() == "OpenWave Chat Mix"
    row.target.setEditText("OpenWave Personal Mix")
    assert row.values()["target"] == "openwave_personal_mix"
    row.target.setEditText("typed_node")
    assert row.values()["target"] == "typed_node"


def test_keys_are_listed_only_while_hotkeys_are_on(cfg):
    window = SettingsWindow(cfg)
    assert all(label.isHidden() for label in window._route_keys)
    assert "F13" not in window.hotkey_note.text()
    window.hotkeys_enabled.setChecked(True)
    assert [label.text() for label in window._route_keys] == ["F13", "F14", "F16"]
    assert not any(label.isHidden() for label in window._route_keys)
    assert "Cancel: F15" in window.hotkey_note.text()


@pytest.mark.parametrize("name, label", [
    ("af_heart.kokoro", "Heart - US female"),
    ("bm_george.kokoro", "George - UK male"),
    ("en_US-joe-medium.onnx", "Joe - US, medium (piper)"),
    ("en_GB-northern_english_male-medium.onnx", "Northern english male - UK, medium (piper)"),
    ("de_DE-thorsten-x_low.onnx", "Thorsten - de-DE, x low (piper)"),
    ("my-own.onnx", "my-own"),
])
def test_voice_names(name, label):
    assert voice_label(Path("/v") / name) == label


def run_until(dialog, done):
    deadline = time.monotonic() + 5
    while not done():
        assert time.monotonic() < deadline
        dialog._tick()
        time.sleep(0.01)


def test_kokoro_can_be_downloaded_from_the_dialog(cfg, monkeypatch):
    asked = []

    def download(precision):
        asked.append(precision)
        kokoro.model_dir().mkdir(parents=True)
        for name in (kokoro.MODELS[precision], kokoro.VOICES_FILE):
            (kokoro.model_dir() / name).write_text("x")
        for voice in kokoro.VOICES:
            (voices.voices_dir() / f"{voice}.kokoro").write_text("x")

    monkeypatch.setattr(kokoro, "download", download)
    monkeypatch.setattr(voices, "available", lambda language: [])
    dialog = VoiceDownloader(None, "int8")
    assert dialog.get_kokoro.isEnabled()
    dialog.get_kokoro.click()
    run_until(dialog, lambda: dialog._worker is None)
    assert asked == ["int8"]
    assert not dialog.get_kokoro.isEnabled() and dialog.get_kokoro.text() == "Installed"
    dialog.accept()
    assert not dialog._timer.isActive()  # or every opened dialog would keep polling


def test_a_failed_download_can_be_retried(cfg, monkeypatch):
    def download(_precision):
        raise OSError("no route to host")

    monkeypatch.setattr(kokoro, "download", download)
    monkeypatch.setattr(voices, "available", lambda language: [])
    dialog = VoiceDownloader(None)
    dialog.get_kokoro.click()
    run_until(dialog, lambda: dialog._worker is None)
    assert "no route to host" in dialog.label.text()
    assert dialog.get_kokoro.isEnabled()
    dialog.accept()


def test_tray_menu_follows_state_changed_elsewhere(cfg):
    pipe = fake_pipeline(cfg)
    tray = Tray(cfg, LocalEngine(pipe))
    assert tray.route_actions["ask_broadcast"].text().endswith("me, squad")
    cfg.tts.enabled = False  # muted from the deck
    cfg.tts.routes["ask_broadcast"] = ["squad"]
    pipe.pinned = True
    tray.icon.contextMenu().aboutToShow.emit()
    assert tray.mute_action.isChecked()
    assert tray.route_actions["ask_broadcast"].text() == "Ask for the squad: spoken on squad"
    assert tray.show_last_action.text() == "Hide last answer"
    tray.set_status("» eta to microtech")
    assert tray.status_action.text() == "Thinking: eta to microtech"
    tray.icon.hide()
