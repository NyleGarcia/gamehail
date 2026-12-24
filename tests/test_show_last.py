"""Show Last Answer: the pipeline's toggle and the overlay's pinned state."""

from __future__ import annotations

import os
from queue import Queue
from types import SimpleNamespace

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtGui, QtWidgets  # noqa: E402

from gamehail import pipeline as pipeline_mod  # noqa: E402
from gamehail.config import Config, OverlayConfig  # noqa: E402
from gamehail.engine_client import LocalEngine  # noqa: E402
from gamehail.overlay import Overlay  # noqa: E402
from gamehail.pipeline import Pipeline  # noqa: E402
from gamehail.ui.app import Dispatcher  # noqa: E402


class FakeBackend:
    def __init__(self):
        self.chunks = ["Port ", "Olisar"]
        self.during = None

    def ask(self, question, images=None):
        for text in self.chunks:
            yield SimpleNamespace(text=text, final=False)
            if self.during:
                self.during()
        yield SimpleNamespace(text="", final=True)


@pytest.fixture
def rig(monkeypatch):
    """A real pipeline, dispatcher and overlay; only the model and speech are fake."""
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    backend = FakeBackend()
    speaker = SimpleNamespace(begin=lambda route: None, feed=lambda text: None,
                              flush=lambda: None, cancel=lambda: None)
    monkeypatch.setattr(pipeline_mod, "make_backend", lambda cfg: backend)
    monkeypatch.setattr(pipeline_mod, "Speaker", lambda cfg: speaker)
    monkeypatch.setattr(Pipeline, "refresh_module", lambda self, force=False: None)
    pipe = Pipeline(Config(), Queue())
    overlay = Overlay(OverlayConfig())
    ui = Dispatcher(pipe.events, overlay, None, parent=app, engine=LocalEngine(pipe))
    ui._timer.stop()  # drained by hand
    yield pipe, overlay, ui, backend
    overlay.hide()
    ui.setParent(None)


def right_click(overlay):
    where = QtCore.QPointF(5, 5)
    button = QtCore.Qt.MouseButton.RightButton
    overlay.mousePressEvent(QtGui.QMouseEvent(
        QtCore.QEvent.Type.MouseButtonPress, where, where, button, button,
        QtCore.Qt.KeyboardModifier.NoModifier))


def test_a_right_click_ends_the_pin(rig):
    pipe, overlay, ui, _ = rig
    pipe.ask("where is the shop")
    pipe.toggle_last_answer()
    ui.drain()
    right_click(overlay)
    assert not overlay.isVisible() and not pipe.pinned
    assert pipe.toggle_last_answer()["state"] == "pinned"   # shown again, not "hidden"


def test_pins_question_and_answer_without_a_timer_then_hides(rig):
    pipe, overlay, ui, _ = rig
    pipe.ask("where is the shop")
    ui.drain()
    assert overlay._hide_timer.isActive()

    assert pipe.toggle_last_answer() == {
        "pinned": True, "has_answer": True, "state": "pinned"}
    ui.drain()
    assert overlay.isVisible() and overlay.pinned
    assert not overlay._hide_timer.isActive()
    assert overlay.status.text() == "where is the shop"
    assert overlay.body.text() == "Port Olisar"

    assert pipe.toggle_last_answer()["state"] == "hidden"
    ui.drain()
    assert not overlay.isVisible() and not overlay.pinned


def test_no_answer_yet_auto_hides_and_does_not_leak_into_the_next_answer(rig):
    pipe, overlay, ui, backend = rig
    assert pipe.toggle_last_answer() == {
        "pinned": False, "has_answer": False, "state": "no answer yet"}
    ui.drain()
    assert overlay.isVisible() and "No answer yet" in overlay.body.text()
    assert overlay._hide_timer.isActive()

    # A preset question sends no status first, so nothing else clears the box.
    seen = []
    backend.during = lambda: (ui.drain(), seen.append(overlay.body.text()))
    pipe.ask("where")
    assert seen == ["Port ", "Port Olisar"]


def test_new_question_replaces_the_pin(rig):
    pipe, overlay, ui, backend = rig
    pipe.ask("first")
    pipe.toggle_last_answer()
    ui.drain()

    backend.chunks = ["Lorville"]
    pipe.ask("second")
    ui.drain()
    assert not pipe.pinned and not overlay.pinned
    assert overlay.body.text() == "Lorville"
    assert overlay._hide_timer.isActive()


def test_listening_unpins(rig):
    pipe, overlay, ui, _ = rig
    pipe.ask("first")
    pipe.toggle_last_answer()
    pipe._emit("status", "listening")
    ui.drain()
    assert not pipe.pinned and not overlay.pinned
    assert overlay.body.text() == ""


def test_pressed_mid_stream_the_rest_of_the_new_answer_takes_over(rig):
    pipe, overlay, ui, backend = rig
    pipe.ask("first")
    backend.chunks = ["A", "B"]
    replies = []

    def press_once():
        if not replies:
            replies.append(pipe.toggle_last_answer())
            ui.drain()
            assert overlay.body.text() == "Port Olisar"
            assert overlay.status.text() == "first"
        else:
            ui.drain()
            assert overlay.body.text() == "AB"

    backend.during = press_once
    pipe.ask("second")
    ui.drain()
    assert replies[0]["pinned"]
    assert not pipe.pinned and not overlay.pinned


def test_hiding_does_not_claim_idle_while_a_question_runs(rig):
    pipe, _, _, _ = rig
    pipe.ask("first")
    pipe._emit("status", "» second")
    pipe.toggle_last_answer()
    pipe.toggle_last_answer()
    assert pipe.status()["state"] == "» second"


def test_move_overlay_ends_the_pin(rig):
    pipe, overlay, ui, _ = rig
    pipe.ask("first")
    pipe.toggle_last_answer()
    pipe.events.put(("move_overlay", ""))  # what the tray menu queues
    ui.drain()
    assert not pipe.pinned and not overlay.pinned
    assert overlay._hide_timer.isActive()
    assert pipe.toggle_last_answer()["pinned"] is True


def test_without_an_overlay_the_answer_goes_to_the_tray(rig):
    pipe, _, _, _ = rig
    pipe.cfg.overlay.enabled = False
    notes = []
    tray = SimpleNamespace(set_status=lambda text: None,
                           notify=lambda title, body: notes.append((title, body)))
    ui = Dispatcher(pipe.events, None, tray, engine=LocalEngine(pipe))
    pipe.ask("first")
    ui.drain()
    notes.clear()
    for _ in range(2):
        reply = pipe.toggle_last_answer()
        assert reply["pinned"] is False and reply["has_answer"] is True
    ui.drain()
    assert notes == [("first", "Port Olisar")] * 2
