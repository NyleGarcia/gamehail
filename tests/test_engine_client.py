"""The socket client: what it sends, what it makes of the stream, and coming back."""

from __future__ import annotations

import threading
import time
from pathlib import Path
from queue import Empty, Queue
from types import SimpleNamespace

import pytest
from fake_engine import FakeEngine

from gamehail import engine_client as ec
from gamehail import ipc
from gamehail.config import Config

ONLINE = [("engine", "online"), ("changed", "config")]


def wait_for(condition, seconds=5.0):
    deadline = time.monotonic() + seconds
    while not condition():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.005)


class Rig:
    def __init__(self, path):
        self.path = path
        self.engine = FakeEngine(path)
        self.client = ec.SocketEngine(path, ui="overlay", timeout=0.5)
        self.got: list[tuple[str, str]] = []

    def drain(self):
        while True:
            try:
                self.got.append(self.client.events.get_nowait())
            except Empty:
                return self.got

    def wait(self, *events):
        """Until exactly these events have arrived since the last time."""
        want = list(events)
        try:
            wait_for(lambda: len(self.drain()) >= len(want))
            time.sleep(0.03)
        finally:
            got, self.got = list(self.drain()), []
        assert got == want

    def attach(self):
        self.engine.start()
        self.client.start()
        wait_for(lambda: self.engine.surfaces)
        self.wait(*ONLINE, *([("status", self.engine.state["state"])]
                             if self.engine.state["state"] != "idle" else []))


@pytest.fixture
def rig(tmp_path, monkeypatch):
    monkeypatch.setattr(ec, "BACKOFF_S", (0.02, 0.05))
    rig = Rig(tmp_path / "engine.sock")
    yield rig
    rig.client.close()
    rig.engine.stop()
    assert not rig.engine.complaints


def test_every_command_is_the_contracts_line(rig):
    rig.engine.start()
    c, engine = rig.client, rig.engine
    c.trigger("ask_voice", True)
    c.trigger("ask_voice", False)
    c.trigger("cancel", True)
    c.trigger("cancel", False)
    c.ask("eta", route="ask_broadcast")
    c.stop_speaking()
    c.reset()
    c.set_muted(True)
    assert c.toggle_last_answer() == ec.ShowLast(False, True, "shown in the tray")
    c.move_overlay()
    c.overlay_dismissed()
    assert c.reload() == ec.Reloaded()
    assert c.input_devices() == [ec.InputDevice("alsa_input.yeti", "Blue Yeti")]
    assert c.mic_test("", 3.0) == ec.MicResult(0.42, 3.0, "testing one two")
    c.stop_sample()
    assert c.refresh().muted
    c.quit()
    assert engine.seen == [
        {"cmd": "press", "action": "ask_voice"}, {"cmd": "release", "action": "ask_voice"},
        {"cmd": "cancel"}, {"cmd": "ask", "text": "eta", "route": "ask_broadcast"},
        {"cmd": "cancel", "speech_only": True}, {"cmd": "reset"}, {"cmd": "mute", "on": True},
        {"cmd": "show-last"}, {"cmd": "move-overlay"}, {"cmd": "unpin"}, {"cmd": "reload"},
        {"cmd": "devices"},
        {"cmd": "mic-test", "device": "", "seconds": 3.0}, {"cmd": "say", "stop": True},
        {"cmd": "quit"}]


def test_drafts_are_the_contracts_lines(rig):
    rig.engine.start()
    c, engine = rig.client, rig.engine
    draft = {"instructions": "Be brief.", "mishears": {"Halsey": "Hull C"}}
    engine.warnings, engine.notes = ["knowledge_dir: the folder is not there"], 3
    view = c.prompt("star-citizen", draft)
    assert (view.game, view.name, view.notes) == ("star-citizen", "Star Citizen", 3)
    assert [p.source for p in view.parts] == ["built-in", "server", "player"]
    assert view.parts[2].text.endswith("Be brief.")
    assert view.heard_by_others == ("squad",) and view.warnings == tuple(engine.warnings)
    assert c.reload().warnings == tuple(engine.warnings)
    assert c.try_question("What does a Halsey carry?", advanced=draft) == ec.Tried(
        "What does a Hull C carry?", "It carries 4,608 SCU.",
        (ec.Lookup("cargo", {"ship": "Hull C"}),), ("routes.md",), 4.2, view.warnings)
    c.stop_trying()
    assert engine.seen == [
        {"cmd": "prompt", "game": "star-citizen", "advanced": draft}, {"cmd": "reload"},
        {"cmd": "try", "question": "What does a Halsey carry?", "advanced": draft},
        {"cmd": "try", "stop": True}]


def test_a_tried_question_can_be_stopped(rig):
    rig.engine.start()
    rig.engine.try_answers.clear()
    got = []

    def ask():
        try:
            rig.client.try_question("slow")
        except ec.EngineError as exc:
            got.append(str(exc))
    asking = threading.Thread(target=ask)
    asking.start()
    wait_for(lambda: rig.engine._trying)
    with pytest.raises(ec.EngineError, match="already being tried"):
        rig.client.try_question("second")
    rig.client.stop_trying()
    asking.join(5)
    assert got == ["cancelled"]


def test_a_ui_that_starts_first_waits_for_the_engine(rig):
    rig.client.start()
    rig.wait(("engine", "offline"))
    time.sleep(0.2)
    assert not rig.drain()  # said once, however often it tries
    with pytest.raises(ec.EngineOffline, match="not running"):
        rig.client.reset()
    rig.engine.start()
    rig.wait(*ONLINE)
    assert rig.client.connected and rig.client.status().engine == "gamehaild"
    assert rig.engine.seen[0] == {"cmd": "subscribe", "ui": "overlay",
                                  "events": ["key", "level", "changed", "card"]}


def test_an_engine_that_dies_while_listening_leaves_nothing_on_screen(rig):
    rig.attach()
    rig.engine.emit("key", "down")
    rig.engine.emit("status", "listening")
    rig.engine.emit("level", "0.25")
    rig.wait(("status", "listening"))  # key and level never wake the Qt thread
    assert rig.client.key_held() and rig.client.mic_level() == 0.25
    rig.engine.stop()
    rig.wait(("hide", ""), ("engine", "offline"))
    assert not rig.client.key_held() and rig.client.mic_level() is None

    rig.engine = FakeEngine(rig.path).start()
    rig.wait(*ONLINE)


def test_a_pinned_answer_goes_with_the_engine_that_could_unpin_it(rig):
    rig.attach()
    rig.engine.emit("show_last", '{"question": "q", "answer": "a"}')
    wait_for(lambda: rig.client.status().pinned)
    rig.drain(), rig.got.clear()
    rig.engine.stop()
    rig.wait(("hide", ""), ("engine", "offline"))


def test_a_finished_answer_stays_when_the_engine_goes(rig):
    rig.attach()
    for event in (("status", "» q"), ("answer", ""), ("append", "A"), ("answer", "A")):
        rig.engine.emit(*event)
    rig.engine.emit("quit", "")  # a restart: not for the UI
    rig.engine.stop()
    rig.wait(("status", "» q"), ("answer", ""), ("append", "A"), ("answer", "A"),
             ("engine", "offline"))


def test_attached_in_the_middle_of_an_answer_it_is_opened_first(rig):
    """Or the overlay would keep it behind "Thinking…": the opening event went by before."""
    rig.engine.state["state"] = "» where to sell"
    rig.attach()
    rig.engine.emit("append", "18.")
    rig.engine.emit("answer", "Area 18.")
    rig.wait(("answer", ""), ("append", "18."), ("answer", "Area 18."))


def test_attached_before_the_answer_opens_it_is_not_opened_twice(rig):
    rig.engine.state["state"] = "» where to sell"
    rig.attach()
    rig.engine.emit("answer", "")
    rig.engine.emit("append", "Area")
    rig.wait(("answer", ""), ("append", "Area"))


def test_the_card_that_is_up_when_attaching_comes_after_what_opens_its_answer(rig):
    rig.engine.start()
    rig.engine.state["state"] = "» where is it"
    rig.client.start()
    rig.wait(*ONLINE, ("status", "» where is it"))
    rig.engine.emit("card", '{"name": "It"}')
    rig.engine.emit("append", "Over ")
    rig.wait(("answer", ""), ("card", '{"name": "It"}'), ("append", "Over "))
    rig.engine.emit("card", "")
    rig.wait(("card", ""))


def test_a_frozen_engine_is_noticed_and_said(rig, monkeypatch):
    monkeypatch.setattr(ec, "WATCH_S", 0.05)
    monkeypatch.setattr(ec, "PROBE_S", 0.1)
    rig.attach()
    rig.engine.emit("status", "transcribing")
    rig.wait(("status", "transcribing"))
    time.sleep(0.2)
    assert not rig.drain() and rig.engine.asked  # slow is fine as long as it answers
    rig.engine.frozen.set()
    rig.wait(("hide", ""), ("engine", "stalled"))
    with pytest.raises(ec.EngineStalled, match="not answering"):
        rig.client.reset()
    rig.engine.frozen.clear()
    rig.engine.state["state"] = "idle"
    rig.wait(*ONLINE)


def test_a_question_that_ended_without_a_word_is_taken_down(rig, monkeypatch):
    monkeypatch.setattr(ec, "WATCH_S", 0.05)
    rig.attach()
    rig.engine.emit("status", "listening")
    rig.engine.state["state"] = "idle"  # and no event says so
    rig.wait(("status", "listening"), ("hide", ""))
    asked = rig.engine.asked
    time.sleep(0.2)
    assert rig.engine.asked == asked  # an idle engine is left alone


def test_quitting_ends_the_ui_only_when_the_user_asked(rig):
    rig.attach()
    rig.client.quit()
    wait_for(lambda: ("quit", "") in rig.drain())


def test_the_python_daemon_is_recognised_and_left_alone(tmp_path):
    """Against the real one's socket: `subscribe` is unknown to it."""
    server = ipc.ControlServer(SimpleNamespace(), tmp_path / "py.sock")
    server.start()
    client = ec.SocketEngine(tmp_path / "py.sock", ui="overlay")
    try:
        client.start()
        assert client.events.get(timeout=5) == ("engine", "incompatible")
        client._thread.join(5)
        assert not client._thread.is_alive() and not client.connected
    finally:
        client.close()
        server.close()


def test_lines_that_make_no_sense_do_not_end_the_stream(rig):
    rig.attach()
    conn = rig.engine._streams[0][0]
    conn.sendall(b'nonsense\n[1]\n{"no": "kind"}\n{"kind": "hi')
    time.sleep(0.05)
    conn.sendall(b'de", "payload": ""}\n')
    rig.wait(("hide", ""))


def test_the_uis_config_follows_the_file_the_engine_runs_on(tmp_path):
    path = tmp_path / "other.toml"
    path.write_text(f'work_dir = "{tmp_path}"\n[overlay]\nenabled = false\nwidth = 700\n'
                    "[hotkeys]\nenabled = true\n")
    client = ec.SocketEngine(tmp_path / "none.sock")
    client._status = ec.Status(config=str(path))
    cfg = Config()
    overlay = cfg.overlay
    client.sync_config(cfg)
    assert cfg.overlay is overlay and overlay.width == 700 and cfg.hotkeys.enabled
    assert overlay.enabled  # there is a window, whatever the file says now
    assert cfg.path == path
    path.write_text("[overlay\n")
    client.sync_config(cfg)  # a file in the middle of an edit changes nothing
    assert overlay.width == 700


def test_downloading_voices_does_not_unmute(rig):
    rig.engine.state["muted"] = True
    rig.engine.start()
    rig.client.voices_changed()
    assert rig.engine.commands() == ["reload", "mute"]
    assert rig.client.events.get_nowait() == ("changed", "config")  # no stream to bring it


def test_the_in_process_engine_reads_what_was_saved(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path}"\n')
    from gamehail import config

    cfg = config.load(path)
    pipe = SimpleNamespace(cfg=cfg, events=Queue(), module=None, refresh_module=lambda force: None,
                           recorder=SimpleNamespace(device=None))
    engine = ec.LocalEngine(pipe)
    config.save_patch({"stt": {"input_device": "Yeti"}, "backend": {"mode": "oneshot"}}, path)
    assert engine.reload() == ec.Reloaded(("backend.mode",))
    assert pipe.recorder.device == "Yeti"
    assert pipe.events.get_nowait() == ("changed", "config")


def test_the_socket_path_is_the_daemons():
    assert ec.default_socket_path() == ipc.default_socket_path()
    assert isinstance(ec.default_socket_path(), Path)
