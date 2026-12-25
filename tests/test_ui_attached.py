"""`gamehail ui`: the same windows on an engine in another process.

No engine, sound, microphone or desktop here: tests/fake_engine.py speaks the protocol and
Qt runs offscreen.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import threading
import time
import tomllib
from pathlib import Path

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from fake_engine import FakeEngine  # noqa: E402
from PyQt6 import QtCore, QtGui, QtWidgets  # noqa: E402

from gamehail import config, engine_client, gamemodules, kokoro, voices  # noqa: E402
from gamehail.overlay import Overlay  # noqa: E402
from gamehail.ui import settings as settings_mod  # noqa: E402
from gamehail.ui import voicepicker  # noqa: E402
from gamehail.ui.app import Dispatcher, Hotkeys  # noqa: E402
from gamehail.ui.settings import SettingsWindow  # noqa: E402
from gamehail.ui.tray import Tray  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
CHAT = "openwave_chat_mix"
CONFIG = f"""
[stt]
input_device = "Old PortAudio Mic"
[tts]
voice_model = "/v/af_heart.kokoro"
[[tts.channels]]
name = "me"
target = "mine"
volume = 0.2
[[tts.channels]]
name = "squad"
target = "{CHAT}"
app_name = "gamehail-squad"
volume = 0.6
"""


def pump(condition, seconds=5.0):
    deadline = time.monotonic() + seconds
    while not condition():
        assert time.monotonic() < deadline, "timed out"
        QtWidgets.QApplication.processEvents()
        time.sleep(0.005)


class Ui:
    """What `run_ui` puts together, without the event loop."""

    def __init__(self, path, cfg):
        self.cfg = cfg
        self.engine = engine_client.SocketEngine(path, ui="overlay", timeout=1.0)
        self.overlay = Overlay(cfg.overlay, key_held=self.engine.key_held,
                               mic_level=self.engine.mic_level)
        self.tray = Tray(cfg, self.engine)
        self.told = []
        self.tray.tell = self.told.append
        self.pump = Dispatcher(self.engine.events, self.overlay, self.tray,
                               engine=self.engine, cfg=cfg)
        self.pump.engine_changed.connect(self.tray.set_engine)
        self.pump.config_changed.connect(self.tray.config_changed)

    def says(self):
        return self.tray.status_action.text()


@pytest.fixture
def rig(monkeypatch, tmp_path):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "data"))
    monkeypatch.setattr(engine_client, "BACKOFF_S", (0.02, 0.05))
    monkeypatch.setattr(settings_mod, "pipewire_sinks",
                        lambda: {"mine": "My Mix", CHAT: "Chat Mix"})
    monkeypatch.setattr(settings_mod, "default_sink", lambda: "speakers")
    monkeypatch.setattr(gamemodules, "detect", lambda *a, **k: None)
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path / "work"}"\n' + CONFIG)
    fake = FakeEngine(tmp_path / "engine.sock", config=str(path))
    ui = Ui(fake.path, config.load(path))
    yield ui, fake
    ui.engine.close()
    fake.finish()
    fake.stop()
    ui.tray.icon.hide()
    ui.overlay.hide()
    ui.pump._timer.stop()
    app.processEvents()
    assert not fake.complaints


def attach(rig):
    ui, fake = rig
    fake.start()
    ui.engine.start()
    pump(lambda: ui.says() == "Ready" and fake.surfaces == ["overlay"])
    return ui, fake


# -- the engine comes and goes -----------------------------------------------------------


def test_the_tray_says_there_is_no_engine_and_recovers(rig):
    ui, fake = rig
    ui.engine.start()
    pump(lambda: "not running" in ui.says())
    assert "not running" in ui.tray.icon.toolTip()
    assert not ui.tray.mute_action.isEnabled()
    fake.start()
    pump(lambda: ui.says() == "Ready")
    assert ui.tray.mute_action.isEnabled()
    assert ui.tray.route_actions["ask_voice"].text() == "Ask: spoken on me"


def test_a_restart_mid_question_leaves_no_overlay_behind(rig):
    ui, fake = attach(rig)
    fake.emit("key", "down")
    fake.emit("status", "listening")
    pump(ui.overlay.isVisible)
    fake.stop()
    pump(lambda: "not running" in ui.says())
    assert not ui.overlay.isVisible() and not ui.overlay._meter_timer.isActive()
    again = FakeEngine(fake.path, config=fake.state["config"]).start()
    try:
        pump(lambda: ui.says() == "Ready")
        assert not ui.overlay.isVisible()
    finally:
        again.stop()


def test_what_a_dead_engine_was_saying_does_not_come_back(rig):
    ui, fake = attach(rig)
    for event in (("status", "» q"), ("answer", ""), ("append", "half an ans")):
        fake.emit(*event)
    pump(lambda: ui.overlay.body.text() == "half an ans")
    fake.stop()
    pump(lambda: "not running" in ui.says())
    assert not ui.overlay.isVisible()
    ui.overlay.handle("status", "listening")
    assert not ui.overlay._key_timer.isActive()  # nothing unfinished behind it


def test_attached_mid_answer_the_answer_is_shown(rig):
    ui, fake = rig
    fake.state["state"] = "» where to sell"
    fake.start()
    ui.engine.start()
    pump(ui.overlay.isVisible)
    assert ui.overlay.status.text() == "where to sell"
    pump(lambda: fake.surfaces)
    fake.emit("append", "18.")
    fake.emit("answer", "Area 18.")
    pump(lambda: ui.overlay.body.text() == "Area 18.")
    assert ui.overlay.status.text() == "where to sell"
    assert ui.overlay._hide_timer.isActive()


def test_the_python_daemon_is_named_and_the_ui_ends(rig, monkeypatch):
    ui, fake = rig
    fake.replies["subscribe"] = {"ok": False, "error": "unknown cmd 'subscribe'"}
    done = []
    monkeypatch.setattr("gamehail.ui.app.QtCore.QTimer.singleShot",
                        lambda _ms, slot: done.append(slot))
    fake.start()
    ui.engine.start()
    pump(lambda: done)
    assert "Python gamehail is running" in ui.told[0]
    assert "Python gamehail" in ui.says()


# -- the Qt thread never waits ---------------------------------------------------------


def test_a_frozen_engine_does_not_freeze_the_ui(rig):
    ui, fake = attach(rig)
    fake.frozen.set()
    try:
        started = time.monotonic()
        ui.tray._on_stop_speaking()
        ui.tray._on_mute(True)
        ui.tray.icon.contextMenu().aboutToShow.emit()
        ui.tray.open_settings()
        window = ui.tray._settings
        window._preview_voice()
        window._test_mic()
        window.save()
        window._move_overlay()
        QtWidgets.QApplication.processEvents()
        assert time.monotonic() - started < 0.9  # less than one timeout
        pump(lambda: ui.told)
        assert ui.told[0] == "That did not work: the engine is not answering."
    finally:
        fake.frozen.clear()
    pump(lambda: "say" in fake.commands())  # the queue moves on by itself
    window.close()


# -- the tray --------------------------------------------------------------------------


def test_a_right_click_ends_the_pin_on_the_engine(rig):
    ui, fake = attach(rig)
    ui.engine.toggle_last_answer()
    pump(lambda: ui.overlay.pinned and ui.engine.status().pinned)
    where, button = QtCore.QPointF(5, 5), QtCore.Qt.MouseButton.RightButton
    ui.overlay.mousePressEvent(QtGui.QMouseEvent(
        QtCore.QEvent.Type.MouseButtonPress, where, where, button, button,
        QtCore.Qt.KeyboardModifier.NoModifier))
    assert not ui.overlay.isVisible()  # at once, whatever the engine is doing
    pump(lambda: not fake.state["pinned"] and not ui.engine.status().pinned)
    assert fake.commands() == ["show-last", "unpin"]


def test_the_tray_asks_the_engine(rig):
    ui, fake = attach(rig)
    ui.tray.mute_action.toggle()
    ui.tray._on_stop_speaking()
    ui.tray._on_reset()
    ui.tray._on_show_last()
    pump(lambda: len(fake.commands()) == 4)
    assert fake.seen[1:] == [{"cmd": "mute", "on": True},
                             {"cmd": "cancel", "speech_only": True}, {"cmd": "reset"},
                             {"cmd": "show-last"}]
    pump(lambda: ui.overlay.pinned)
    ui.tray.refresh()
    pump(lambda: ui.tray.show_last_action.text() == "Hide last answer")
    assert ui.tray.mute_action.isChecked()


def test_muted_elsewhere_shows_without_opening_the_menu(rig):
    ui, fake = attach(rig)
    fake.state["muted"] = True
    fake.emit("changed", "muted")
    pump(ui.tray.mute_action.isChecked)
    assert "mute" not in fake.commands()  # reflected, not sent back


def test_a_tick_that_did_not_take_goes_back(rig):
    ui, fake = attach(rig)
    fake.replies["mute"] = {"ok": False, "error": "not supported yet"}
    ui.tray.mute_action.toggle()
    pump(lambda: ui.told)
    assert ui.told == ["That did not work: this engine cannot do that yet."]
    pump(lambda: not ui.tray.mute_action.isChecked())


def test_quit_ends_the_engine_and_then_the_ui(rig, monkeypatch):
    ui, fake = attach(rig)
    ended = []
    monkeypatch.setattr(QtWidgets.QApplication, "quit", lambda: ended.append(True))
    ui.tray._on_quit()
    pump(lambda: ended)
    assert fake.commands() == ["quit"]


# -- the settings window ---------------------------------------------------------------


@pytest.fixture
def window(rig):
    ui, fake = attach(rig)
    window = SettingsWindow(ui.cfg, ui.engine)
    pump(lambda: window.mic.count() == 3)
    yield window, ui, fake
    window.hide()
    window.deleteLater()


def test_microphones_are_the_engines_own(window):
    window, _ui, _fake = window
    assert [window.mic.itemText(i) for i in range(3)] == [
        "System default", "Blue Yeti", "Old PortAudio Mic (not connected)"]
    assert window.mic.currentData() == "Old PortAudio Mic"  # Save would not lose it


def test_saving_writes_the_file_and_tells_the_engine(window, tmp_path):
    window, ui, fake = window
    fake.restart = ["backend.mode"]
    window.mic.setCurrentIndex(1)
    window.font_size.setValue(22)
    window.save()
    pump(lambda: window.status.text().startswith("Saved. Restart"))
    assert window.status.text() == "Saved. Restart gamehail to change: session."
    saved = tomllib.loads((tmp_path / "config.local.toml").read_text())
    assert saved["stt"] == {"input_device": "alsa_input.yeti"}
    assert fake.commands()[-1] == "reload"
    pump(lambda: ui.overlay.cfg.font_size == 22)


def test_the_card_and_the_pages_for_obs(window, tmp_path):
    window, ui, fake = window
    assert not window.obs_squad_only.isEnabled() and window.obs_note.isHidden()
    window.overlay_card.setChecked(False)
    window.obs_enabled.setChecked(True)
    window.obs_squad_only.setChecked(True)
    fake.state["obs"] = "failed: port 47811 is used by another program"
    window.save()
    pump(lambda: not window.obs_note.isHidden())
    assert "Port 47811 is used by another program." in window.obs_note.text()
    saved = tomllib.loads((tmp_path / "config.local.toml").read_text())
    assert saved["obs"] == {"enabled": True, "squad_only": True}
    pump(lambda: ui.overlay.cfg.card is False)

    # Another port, set in the file.
    fake.state["obs"] = "http://127.0.0.1:5000"
    window.save()
    pump(window.obs_note.isHidden)
    window.obs_copy["all"].click()
    assert QtWidgets.QApplication.clipboard().text() == "http://127.0.0.1:5000/all"
    assert window.obs_copy["all"].text() == "Copied"


def test_saving_without_an_engine_still_saves_and_shows(window, tmp_path):
    window, ui, fake = window
    fake.stop()
    pump(lambda: "not running" in ui.says())
    window.font_size.setValue(21)
    window.save()
    pump(lambda: "reads this when it starts" in window.status.text())
    assert "not running" in window.status.text()
    assert tomllib.loads((tmp_path / "config.local.toml").read_text())[
        "overlay"]["font_size"] == 21
    pump(lambda: ui.overlay.cfg.font_size == 21)


def test_a_config_the_engine_will_not_read_is_reported(window):
    window, _ui, fake = window
    fake.replies["reload"] = {"ok": False, "error": "config: unknown key 'colour'"}
    window.save()
    pump(lambda: "not applied" in window.status.text())
    assert "unknown key 'colour'" in window.status.text()


def test_the_microphone_test_is_the_engines(window):
    window, _ui, fake = window
    window._test_mic()
    assert "Speak now" in window.mic_result.text() and not window.mic_test.isEnabled()
    pump(window.mic_test.isEnabled)
    assert window.mic_result.text() == "Level 42%. Heard: testing one two"
    assert fake.seen[-1] == {"cmd": "mic-test", "device": "Old PortAudio Mic", "seconds": 3.0}
    fake.replies["mic-test"] = {"ok": False, "error": "could not open this microphone: gone"}
    window._test_mic()
    pump(window.mic_test.isEnabled)
    assert window.mic_result.text() == "Could not open this microphone: gone."


def test_a_preview_is_spoken_by_the_engine_on_the_users_output(window):
    window, _ui, fake = window
    window._preview_voice()
    pump(lambda: "say" in fake.commands())
    said = fake.seen[-1]
    assert said["target"] == "mine" and said["volume"] == 0.2
    assert said["voice"] == "/v/af_heart.kokoro" and said["sentences"][0] == "This is Heart."
    assert window.preview_voice.text() == "Stop"
    window._preview_voice()
    pump(lambda: fake.seen[-1] == {"cmd": "say", "stop": True})
    assert window.preview_voice.text() == "Preview" and window.status.text() == ""


def test_a_sample_that_ends_or_fails_is_noticed(window):
    window, _ui, fake = window
    window._preview_voice()
    pump(lambda: "say" in fake.commands())
    fake.finish()
    pump(lambda: window.sampler.key is None)
    assert window.status.text() == ""
    fake.replies["say"] = {"ok": True, "played": False, "stopped": False}
    window._preview_voice()
    pump(lambda: "no sound" in window.status.text())
    fake.replies["say"] = {"ok": False, "error": "no voice is installed"}
    window._preview_voice()
    pump(lambda: window.status.text() == "Cannot speak: no voice is installed.")


def test_nothing_from_the_settings_window_reaches_voice_chat(window):
    window, _ui, fake = window
    for row in window.channel_rows:  # the second test ends the first
        seen = fake.commands().count("say")
        row.test.click()
        pump(lambda: fake.commands().count("say") > seen)
    me, squad = [m for m in fake.seen if m["cmd"] == "say"]
    assert me["target"] == "mine" and squad["target"] == "mine"
    assert squad["sentences"] == ["gamehail on channel squad."] and squad["volume"] == 0.6
    assert squad["app_name"] != "gamehail-squad"
    assert "voice chat hears squad" in window.status.text()
    fake.finish()
    pump(lambda: window.sampler.key is None)

    window.channel_rows[0].target.setEditText(CHAT)
    settings_mod.default_sink = lambda: CHAT  # undone by the fixture's monkeypatch
    before = len(fake.seen)
    for row in window.channel_rows:
        row.test.click()
    window._preview_voice()
    QtWidgets.QApplication.processEvents()
    assert "squad" in window.status.text() and len(fake.seen) == before


def test_a_stop_right_after_play_never_overtakes_the_next_sample(window):
    window, _ui, fake = window
    for _ in range(5):
        window._preview_voice()  # play, stop, play, stop, play
    pump(lambda: fake.commands() and "sentences" in fake.seen[-1])
    time.sleep(0.05)
    assert "sentences" in fake.seen[-1] and window.sampler.key is not None


# -- hotkeys ---------------------------------------------------------------------------


def test_hotkeys_are_read_here_and_sent(rig, monkeypatch):
    ui, fake = attach(rig)
    made = []

    class Listener:
        def __init__(self, cfg, handler):
            self.cfg, self.press, self.running = cfg, handler, False
            made.append(self)

        def start(self):
            self.running = True

        def stop(self):
            self.running = False

    monkeypatch.setattr("gamehail.hotkeys.HotkeyListener", Listener)
    keys = Hotkeys(ui.cfg, ui.engine)
    keys.sync()
    assert not made  # off by default
    ui.cfg.hotkeys.enabled = True
    keys.sync()
    keys.sync()
    assert len(made) == 1 and made[0].running
    made[0].press("ask_voice", True)
    assert fake.commands() == ["press"]
    ui.cfg.hotkeys.ask_voice = "KEY_F20"
    keys.sync()  # rebound with the key down: the engine must not go on recording
    assert fake.commands() == ["press", "release"]
    assert not made[0].running and made[1].cfg.ask_voice == "KEY_F20"
    made[1].press("ask_voice", True)
    fake.replies["release"] = {"ok": False, "error": "no"}
    made[1].press("ask_voice", False)  # refused: logged, the listener lives on

    ui.engine.close()  # not attached: gamehaild reads the keys itself now
    ui.engine._connected = False
    sent = len(fake.commands())
    made[1].press("ask_voice", True)
    made[1].press("ask_voice", False)
    assert len(fake.commands()) == sent


# -- the process -----------------------------------------------------------------------


def environment(tmp_path, sock):
    return {**os.environ, "QT_QPA_PLATFORM": "offscreen", "XDG_RUNTIME_DIR": str(tmp_path),
            "XDG_CONFIG_HOME": str(tmp_path / "c"), "XDG_DATA_HOME": str(tmp_path / "d"),
            "XDG_CACHE_HOME": str(tmp_path / "k"), "GAMEHAIL_SOCKET": str(sock),
            "PYTHONPATH": str(ROOT / "src")}


HEAVY = ("numpy", "sounddevice", "faster_whisper", "ctranslate2", "onnxruntime",
         "kokoro_onnx", "nvidia", "gamehail.pipeline", "gamehail.stt", "gamehail.tts",
         "gamehail.kokoro", "gamehail.samples", "gamehail.capture.audio", "gamehail.backends")


def test_the_attached_ui_loads_nothing_of_the_engine(tmp_path):
    """Everything it can show is opened, then its modules and mapped files are looked at."""
    fake = FakeEngine(tmp_path / "e.sock").start()
    script = tmp_path / "probe.py"
    script.write_text(f"""
import json, sys, time
from gamehail import cli
from PyQt6 import QtCore, QtWidgets
from gamehail.ui import app as app_mod
from gamehail.ui.tray import Tray
QtWidgets.QSystemTrayIcon.isSystemTrayAvailable = staticmethod(lambda: True)
trays = []
class Kept(Tray):
    def __init__(self, *a):
        super().__init__(*a)
        trays.append(self)
app_mod.Tray = Kept
def look():
    trays[0].open_settings()
    trays[0]._settings._preview_voice()
    trays[0]._settings._test_mic()
    QtCore.QTimer.singleShot(700, report)
def report():
    maps = open("/proc/self/maps").read()
    libs = [n for n in ("libcuda", "nvidia", "cudnn", "cublas", "onnxruntime", "ctranslate2",
                        "portaudio", "kokoro", "openblas") if n in maps.lower()]
    kb = {{l.split(":")[0]: int(l.split()[1])
          for l in open("/proc/self/smaps_rollup") if l.startswith(("Pss:", "Rss:"))}}
    loaded = [m for m in {HEAVY!r} if m in sys.modules]
    print(json.dumps({{"loaded": loaded, "libs": libs, **kb}}), flush=True)
    app_mod.QtWidgets.QApplication.quit()
real = app_mod.run_ui
def run_ui(cfg, engine):
    app = app_mod._application()
    QtCore.QTimer.singleShot(700, look)
    return real(cfg, engine)
app_mod.run_ui = run_ui
sys.exit(cli.main(["ui"]))
""")
    try:
        done = subprocess.run([sys.executable, str(script)], capture_output=True, text=True,
                              timeout=60, env=environment(tmp_path, fake.path))
    finally:
        fake.finish()
        fake.stop()
    assert done.returncode == 0, done.stderr
    found = json.loads(done.stdout.splitlines()[-1])
    print(found)
    assert found["loaded"] == [] and found["libs"] == []
    assert found["Rss"] < 250_000  # kB; the Python daemon is about 1.3 GB
    assert "mic-test" in fake.commands()
    assert not fake.complaints


def run_command(tmp_path, sock):
    return subprocess.Popen([sys.executable, "-m", "gamehail", "ui"], text=True,
                            stderr=subprocess.PIPE, env=environment(tmp_path, sock))


def test_sigterm_ends_the_ui_and_not_the_engine(tmp_path):
    fake = FakeEngine(tmp_path / "e.sock").start()
    ui = run_command(tmp_path, fake.path)
    try:
        pump(lambda: fake.surfaces == ["overlay"], 30)
        time.sleep(0.3)
        ui.send_signal(signal.SIGTERM)
        assert ui.wait(10) == 0
        assert "quit" not in fake.commands()
        pump(lambda: not fake.surfaces)  # and the engine knows it has no overlay now
    finally:
        ui.kill()
        ui.communicate()
        fake.stop()


def test_next_to_the_python_daemon_it_exits_cleanly_and_says_why(tmp_path):
    from types import SimpleNamespace

    from gamehail.ipc import ControlServer

    server = ControlServer(SimpleNamespace(), tmp_path / "e.sock")
    server.start()
    try:
        ui = run_command(tmp_path, server.path)
        _out, err = ui.communicate(timeout=30)
    finally:
        server.close()
    assert ui.returncode == 0 and "Python gamehail is running" in err


def test_the_suffix_kept_apart_from_kokoro_is_the_same():
    assert voicepicker.KOKORO_SUFFIX == kokoro.SUFFIX
    assert voices.voices_dir  # what the list comes from, without numpy


def test_no_threads_are_left_by_a_closed_client(rig):
    ui, _fake = attach(rig)
    ui.engine.close()
    assert not any(t.name == "engine-events" for t in threading.enumerate())


def test_the_settings_command_attaches_only_to_an_engine_that_can_reload(rig, monkeypatch):
    from gamehail.ui import app as app_mod

    ui, fake = rig
    made = []

    class Window(SettingsWindow):
        def __init__(self, cfg, engine):
            super().__init__(cfg, engine)
            made.append(engine)

        def show(self):
            pass

    monkeypatch.setenv("GAMEHAIL_SOCKET", str(fake.path))
    monkeypatch.setattr("gamehail.capture.audio.input_devices", lambda: [])
    monkeypatch.setattr(settings_mod, "SettingsWindow", Window)
    monkeypatch.setattr(app_mod.theme, "apply", lambda _app: None)
    monkeypatch.setattr(app_mod, "_quit_on_signals", lambda _events: None)
    monkeypatch.setattr(QtWidgets.QApplication, "exec", lambda *_: 0)
    app_mod.run_settings(ui.cfg)  # nobody there
    fake.start()
    app_mod.run_settings(ui.cfg)
    fake.replies["status"] = {"ok": True, "state": "idle"}  # the Python daemon says no more
    app_mod.run_settings(ui.cfg)
    assert [type(e).__name__ for e in made] == ["NoEngine", "SocketEngine", "NoEngine"]
