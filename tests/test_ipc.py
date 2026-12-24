"""Control-socket protocol tests against a stub pipeline."""

from __future__ import annotations

import sys
from pathlib import Path
from queue import Queue

import pytest

from gamehail.ipc import ControlServer, send
from gamehail.lab import LabError

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "dev.gamehail.sdPlugin"))


class StubSpeaker:
    def __init__(self):
        self.cfg = type("cfg", (), {"enabled": True})()
        self.cancelled = 0

    def cancel(self):
        self.cancelled += 1


class StubBackend:
    def __init__(self):
        self.resets = 0

    def reset(self):
        self.resets += 1


class StubPipeline:
    """Only the surface ControlServer touches."""

    def __init__(self):
        self.triggers: list[tuple[str, bool]] = []
        self.asked: list[tuple] = []
        self.speaker = StubSpeaker()
        self.backend = StubBackend()
        self.events = Queue()
        self.pinned = False
        self.has_answer = True
        self.page = {"url": "https://lab.example/x.html", "name": "Thing"}

    def trigger(self, action, pressed):
        self.triggers.append((action, pressed))

    def ask(self, text, images=None, channels=None):
        self.asked.append((text, images, channels))
        return "answer"

    def reset_backend(self):
        self.backend.reset()

    def route_for(self, action):
        return {"ask_broadcast": ["me", "squad"]}.get(action, ["me"])

    def toggle_last_answer(self):
        self.pinned = self.has_answer and not self.pinned
        return {"pinned": self.pinned, "has_answer": self.has_answer,
                "state": "pinned" if self.pinned else "hidden"}

    def open_page(self):
        if not self.page:
            raise LabError("no page for that")
        return self.page

    def status(self):
        return {"state": "idle", "pinned": self.pinned,
                "muted": not self.speaker.cfg.enabled}


@pytest.fixture
def server(tmp_path):
    pipe = StubPipeline()
    srv = ControlServer(pipe, tmp_path / "gp.sock")
    srv.start()
    yield srv, pipe
    srv.close()


def test_press_and_release_reach_the_pipeline(server):
    srv, pipe = server
    assert send({"cmd": "press", "action": "ask_voice"}, srv.path)["ok"]
    assert send({"cmd": "release", "action": "ask_voice"}, srv.path)["ok"]
    assert pipe.triggers == [("ask_voice", True), ("ask_voice", False)]


def test_unknown_action_is_refused(server):
    srv, pipe = server
    reply = send({"cmd": "press", "action": "launch_missiles"}, srv.path)
    assert reply["ok"] is False
    assert pipe.triggers == []


def test_ask_uses_the_route_when_no_channels_given(server):
    srv, pipe = server
    reply = send({"cmd": "ask", "text": "eta", "route": "ask_broadcast"}, srv.path)
    assert reply["channels"] == ["me", "squad"]
    # ask() runs on a worker thread; give it a moment to land.
    for _ in range(50):
        if pipe.asked:
            break
        import time

        time.sleep(0.02)
    assert pipe.asked[0][0] == "eta"


def test_empty_question_is_refused(server):
    srv, _ = server
    assert send({"cmd": "ask", "text": "   "}, srv.path)["ok"] is False


def test_mute_toggles_and_reports(server):
    srv, pipe = server
    assert send({"cmd": "mute", "on": True}, srv.path)["muted"] is True
    assert pipe.speaker.cfg.enabled is False
    assert pipe.speaker.cancelled == 1
    send({"cmd": "mute", "on": False}, srv.path)
    assert pipe.speaker.cfg.enabled is True


def test_reset_restarts_the_backend(server):
    srv, pipe = server
    assert send({"cmd": "reset"}, srv.path)["ok"]
    assert pipe.backend.resets == 1


def test_bad_json_does_not_kill_the_server(server):
    import socket

    srv, _ = server
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.connect(str(srv.path))
        sock.sendall(b"not json\n")
        reply = sock.makefile("rb").readline()
    assert b"bad json" in reply
    assert send({"cmd": "status"}, srv.path)["ok"]


def test_unknown_command_is_reported(server):
    srv, _ = server
    assert send({"cmd": "explode"}, srv.path)["ok"] is False


def test_show_last_toggles_and_reports(server):
    srv, _ = server
    assert send({"cmd": "show-last"}, srv.path) == {
        "ok": True, "pinned": True, "has_answer": True, "state": "pinned"}
    assert send({"cmd": "status"}, srv.path)["pinned"] is True
    assert send({"cmd": "show-last"}, srv.path)["pinned"] is False


def test_ctl_show_last_prints_the_state(server, capsys):
    from gamehail.cli import main

    srv, _ = server
    assert main(["ctl", "--socket", str(srv.path), "show-last"]) == 0
    assert capsys.readouterr().out.strip() == "pinned"


def test_move_overlay_is_queued_for_the_ui(server):
    srv, pipe = server
    assert send({"cmd": "move-overlay"}, srv.path)["ok"]
    assert pipe.events.get_nowait() == ("move_overlay", "")


def test_open_page_replies_with_the_link_or_the_reason(server):
    srv, pipe = server
    assert send({"cmd": "open-page"}, srv.path) == {
        "ok": True, "url": "https://lab.example/x.html", "name": "Thing"}
    pipe.page = None
    assert send({"cmd": "open-page"}, srv.path) == {"ok": False, "error": "no page for that"}


def test_ctl_open_page_prints_the_link_or_the_reason(server, capsys):
    from gamehail.cli import main

    srv, pipe = server
    argv = ["ctl", "open-page", "--socket", str(srv.path)]
    assert main(argv) == 0
    assert capsys.readouterr().out.strip() == "https://lab.example/x.html"
    pipe.page = None
    assert main(argv) == 1
    assert capsys.readouterr().out.strip() == "no page for that"
