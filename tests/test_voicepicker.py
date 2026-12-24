"""The voice list, and above all where its samples go: never to voice chat.

Nothing here makes a sound: synthesis and the player process are stand-ins.
"""

from __future__ import annotations

import os
import threading
import time
from pathlib import Path
from queue import Queue
from types import SimpleNamespace

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtTest, QtWidgets  # noqa: E402

from gamehail import config, gamemodules, tts, voices  # noqa: E402
from gamehail.capture import audio  # noqa: E402
from gamehail.engine_client import LocalEngine  # noqa: E402
from gamehail.ui import settings as settings_mod  # noqa: E402
from gamehail.ui import voicepicker  # noqa: E402
from gamehail.ui.settings import SettingsWindow  # noqa: E402
from gamehail.ui.voicepicker import VoicePicker, own_output, voice_info  # noqa: E402

Key = QtCore.Qt.Key
CHAT = "openwave_chat_mix"
SINKS = {"mine": "My Mix", CHAT: "OpenWave Chat Mix"}
VOICES = ("af_heart.kokoro", "am_adam.kokoro", "bf_emma.kokoro", "bm_george.kokoro",
          "en_GB-alan-medium.onnx", "en_US-amy-medium.onnx")
ROUTES = {"ask_voice": ["me"], "ask_broadcast": ["me", "squad"]}


def channel(name, target, app_name=None, volume=0.2):
    return {"name": name, "target": target, "app_name": app_name or f"gamehail-{name}",
            "volume": volume, "enabled": True}


# -- where a sample may play -----------------------------------------------------------


@pytest.mark.parametrize("channels, routes, default, target", [
    ([channel("me", "mine"), channel("squad", CHAT)], ROUTES, "speakers", "mine"),
    # The squad listed first, and used for everything.
    ([channel("squad", CHAT), channel("me", "mine")],
     {"ask_voice": ["squad", "me"], "ask_broadcast": ["squad", "me"]}, "speakers", "mine"),
    # Known by what it is for, whatever it is called and wherever it plays.
    ([channel("ops", "null_sink"), channel("me", "mine")],
     {"ask_voice": ["me"], "ask_broadcast": ["ops", "me"]}, "speakers", "mine"),
    # "me" was pointed at the chat mix too: fall back to the speakers.
    ([channel("me", CHAT), channel("squad", CHAT)], ROUTES, "speakers", "default"),
    # A second output shared with the squad's.
    ([channel("me", "null_sink"), channel("squad", "null_sink")], ROUTES, "speakers",
     "default"),
    # The default output is what voice chat hears: nothing is left.
    ([channel("me", "default"), channel("squad", CHAT)], ROUTES, CHAT, None),
    ([channel("squad", "default")], ROUTES, "speakers", None),
    # A target that is gone plays on the default output, so it counts as that.
    ([channel("me", "unplugged"), channel("squad", CHAT)], ROUTES, CHAT, None),
])
def test_samples_go_where_only_the_user_hears_them(channels, routes, default, target):
    sinks = {**SINKS, "null_sink": "Null"}
    output = own_output(channels, routes, default, sinks)
    assert (output and output["target"]) == target
    if output:
        assert output["target"] != CHAT
        assert output["app_name"] not in {c["app_name"] for c in channels
                                          if c["name"] in ("squad", "ops")}


def test_a_player_that_cannot_route_only_has_the_default_output():
    channels = [channel("me", "mine"), channel("squad", "elsewhere")]
    assert own_output(channels, ROUTES, CHAT, {}, player="aplay") is None


def test_a_sample_does_not_carry_the_squads_name_in_the_mixer():
    """OpenWave sends a stream places by its application name."""
    channels = [channel("me", "mine", "gamehail"), channel("squad", CHAT, "gamehail")]
    assert own_output(channels, ROUTES, "speakers", SINKS)["app_name"] == "gamehail-preview"


# -- in the settings window --------------------------------------------------------------


@pytest.fixture
def played(monkeypatch):
    """Every player process that would have been started; each runs until killed."""
    started = []

    class Player:
        def __init__(self, cmd, **_kwargs):
            self.cmd, self.killed = cmd, threading.Event()
            self.stdin = SimpleNamespace(write=lambda pcm: None, close=lambda: None)
            started.append(self)

        def poll(self):
            return 0 if self.killed.is_set() else None

        def kill(self):
            self.killed.set()

        def wait(self, timeout=None):
            self.killed.wait(5)

    monkeypatch.setattr(tts.subprocess, "Popen", Player)
    monkeypatch.setattr(tts, "piper_binary", lambda: "/usr/bin/piper")
    monkeypatch.setattr(tts.Speaker, "_render", lambda *_a: (b"\0\0" * 100, 24000))
    yield started
    for player in started:
        player.kill()


@pytest.fixture
def window(monkeypatch, tmp_path):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "data"))
    monkeypatch.setattr(audio, "input_devices", lambda: ["Headset"])
    monkeypatch.setattr(settings_mod, "pipewire_sinks", lambda: SINKS)
    monkeypatch.setattr(settings_mod, "default_sink", lambda: "speakers")
    monkeypatch.setattr(gamemodules, "detect", lambda *a, **k: None)
    voices.voices_dir().mkdir(parents=True)
    for name in VOICES:
        (voices.voices_dir() / name).write_text("x")
        if name.endswith(".onnx"):
            (voices.voices_dir() / f"{name}.json").write_text("{}")
    path = tmp_path / "config.toml"
    path.write_text(f"""
work_dir = "{tmp_path / 'work'}"
[tts]
voice_model = "{voice('af_heart.kokoro')}"
[[tts.channels]]
name = "squad"
target = "{CHAT}"
app_name = "gamehail-squad"
[[tts.channels]]
name = "me"
target = "mine"
volume = 0.14
""")
    cfg = config.load(path)
    pipe = SimpleNamespace(events=Queue(), speaker=SimpleNamespace(_kokoro="loaded"),
                           cfg=cfg)
    window = SettingsWindow(cfg, LocalEngine(pipe))
    yield window
    window.sampler.stop()
    window.deleteLater()
    app.processEvents()


def voice(name):
    return str(voices.voices_dir() / name)


def wait_for(condition):
    deadline = time.monotonic() + 5
    while not condition():
        assert time.monotonic() < deadline
        QtWidgets.QApplication.processEvents()
        time.sleep(0.005)


def open_picker(window, row=None):
    if row is None:
        return window._voice_picker("Default voice", window.voice.value)
    return window._voice_picker("Voice", row.voice.value, first="Default voice (Heart)")


def test_a_sample_for_the_squads_channel_still_plays_only_to_the_user(window, played):
    row = window.channel_rows[0]
    assert row.channel.name == "squad"
    picker = open_picker(window, row)
    for number, name in enumerate(("bm_george.kokoro", "en_GB-alan-medium.onnx"), start=1):
        picker.rows[voice(name)][1].play.click()
        wait_for(lambda: len(played) == number)
    window._preview_voice()  # one is playing, so this stops it
    window._preview_voice()
    wait_for(lambda: len(played) == 3)
    for player in played:
        command = " ".join(player.cmd)
        assert player.cmd[player.cmd.index("--target") + 1] == "mine"
        assert CHAT not in command and "squad" not in command
        assert player.cmd[player.cmd.index("--volume") + 1] == "0.14"


def test_with_no_output_of_ones_own_nothing_plays_and_it_says_why(window, played):
    window.channel_rows[1].target.setEditText(CHAT)
    settings_mod.default_sink = lambda: CHAT  # undone by the fixture's monkeypatch
    window._preview_voice()
    assert "squad" in window.status.text() and window.sampler.key is None
    assert not played


def test_starting_another_sample_stops_the_first(window, played):
    picker = open_picker(window)
    heart, emma = voice("af_heart.kokoro"), voice("bf_emma.kokoro")
    picker.toggle(heart)
    wait_for(lambda: len(played) == 1)
    assert picker.rows[heart][1].play.playing
    picker.toggle(emma)
    wait_for(played[0].killed.is_set)
    assert picker.rows[emma][1].play.playing and not picker.rows[heart][1].play.playing
    wait_for(lambda: len(played) == 2)
    picker.toggle(emma)  # the same button again is stop
    assert played[1].killed.is_set() and window.sampler.key is None


def test_a_sample_stopped_while_it_is_being_made_is_never_heard(window, played, monkeypatch):
    making, go = threading.Event(), threading.Event()

    def slow(*_args):
        making.set()
        go.wait(5)
        return b"\0\0" * 100, 24000

    monkeypatch.setattr(tts.Speaker, "_render", slow)
    window._preview_voice()
    assert making.wait(5)
    window.sampler.stop()
    go.set()
    wait_for(lambda: not any(t.name == "engine-job" for t in threading.enumerate()))
    assert not played


def test_closing_the_list_stops_the_sample(window, played):
    picker = open_picker(window)
    picker.toggle(voice("af_heart.kokoro"))
    wait_for(lambda: len(played) == 1)
    picker.reject()
    assert played[0].killed.is_set()


def test_a_voice_that_makes_no_sound_is_reported(window, played, monkeypatch):
    monkeypatch.setattr(tts.Speaker, "_render", lambda *_a: (b"", 24000))
    window._preview_voice()
    wait_for(lambda: window.sampler.key is None)
    assert "no sound" in window.status.text() and not played


def test_the_daemons_loaded_model_is_shared(window, played):
    window._preview_voice()
    wait_for(lambda: played)
    assert window.engine._samples._current._kokoro == "loaded"


def test_choosing_for_a_channel_keeps_the_table_compact(window, monkeypatch):
    row = window.channel_rows[0]
    width = row.voice.minimumSizeHint().width()
    monkeypatch.setattr(window, "_pick_voice", lambda *_a, **_k: voice("bm_george.kokoro"))
    row.voice.click()
    assert row.values()["voice_model"] == voice("bm_george.kokoro")
    assert row.voice.toolTip().startswith("George - UK male")
    assert row.voice.minimumSizeHint().width() == width
    monkeypatch.setattr(window, "_pick_voice", lambda *_a, **_k: "")
    row.voice.click()
    assert "voice_model" not in row.values()
    monkeypatch.setattr(window, "_pick_voice", lambda *_a, **_k: None)  # cancelled
    window.voice.click()
    assert window.voice.value == voice("af_heart.kokoro")


# -- the list itself ---------------------------------------------------------------------


def listed(picker):
    return [Path(key).stem for key, (item, _row) in picker.rows.items() if not item.isHidden()]


def test_every_voice_is_listed_with_name_accent_and_gender(window):
    picker = open_picker(window, window.channel_rows[0])
    assert len(picker.rows) == len(VOICES) + 1
    info = {row.info.name: (row.info.accent, row.info.gender)
            for _item, row in picker.rows.values()}
    assert info["Heart"] == ("American", "female")
    assert info["George"] == ("British", "male")
    assert info["Alan"] == ("British", "male")
    assert picker.current_key() == ""  # this channel uses the default voice


@pytest.mark.parametrize("text, found", [
    ("male", ["am_adam", "bm_george", "en_GB-alan-medium"]),  # and not every "female"
    ("british fem", ["bf_emma"]),
    ("uk piper", ["en_GB-alan-medium"]),
    ("GEO", ["bm_george"]),
    ("nobody", []),
])
def test_search(window, text, found):
    picker = open_picker(window)
    picker.search.setText(text)
    assert listed(picker) == found
    assert picker.use.isEnabled() == bool(found)
    assert (picker.current_key() is not None) == bool(found)
    piper = [name.startswith("en_") for name in found]
    assert [h.isHidden() for h, _ in picker._headings] == [False not in piper, True not in piper]


def test_the_list_works_from_the_keyboard(window, monkeypatch):
    picker = open_picker(window)
    asked = []
    monkeypatch.setattr(picker, "_play", asked.append)
    picker.show()
    QtTest.QTest.keyClick(picker.list, Key.Key_Down)
    QtTest.QTest.keyClick(picker.list, Key.Key_Space)
    assert asked == [voice("am_adam.kokoro")]
    QtTest.QTest.keyClick(picker.list, Key.Key_G)  # typing searches
    QtTest.QTest.keyClicks(picker.search, "eo")
    assert picker.search.text() == "geo"
    QtTest.QTest.keyClick(picker.search, Key.Key_Down)
    QtTest.QTest.keyClick(picker.list, Key.Key_Return)
    assert picker.chosen == voice("bm_george.kokoro") and not picker.isVisible()


@pytest.mark.parametrize("name, expected", [
    ("bf_emma.kokoro", ("Emma", "British", "female", "Kokoro")),
    ("en_US-lessac-medium.onnx", ("Lessac", "American", "female", "piper")),
    ("en_US-libritts-high.onnx", ("Libritts", "American", "", "piper")),  # many speakers
    ("de_DE-thorsten-low.onnx", ("Thorsten", "German (Germany)", "male", "piper")),
    ("my-own.onnx", ("my-own", "", "", "piper")),
])
def test_what_is_known_about_a_voice(name, expected):
    info = voice_info(Path("/v") / name)
    assert (info.name, info.accent, info.gender, info.engine) == expected


def test_the_voices_piper_ships_are_not_in_both_lists():
    names = [n for group in voicepicker.PIPER_GENDER.values() for n in group]
    assert len(names) == len(set(names))
