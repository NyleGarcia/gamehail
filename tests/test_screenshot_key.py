"""Asking with a screenshot must not cost the first words, nor claim a picture it lacks."""

from __future__ import annotations

import threading
import time
from pathlib import Path

import numpy as np
import pytest

from gamehail import gamemodules
from gamehail.config import Config
from gamehail.pipeline import Pipeline


@pytest.fixture
def rig(tmp_path, monkeypatch):
    monkeypatch.setattr(gamemodules, "running_processes", lambda: [])
    cfg = Config(work_dir=tmp_path)
    cfg.games.default = "generic"
    cfg.hotkeys.min_hold_ms = 0
    pipe = Pipeline(cfg)
    asked, done, order = [], threading.Event(), []
    monkeypatch.setattr(pipe.recorder, "start", lambda: order.append("mic"))
    monkeypatch.setattr(pipe.recorder, "stop", lambda: np.ones(10, dtype="float32"))
    monkeypatch.setattr(pipe.transcriber, "transcribe", lambda _a: "what is this")
    monkeypatch.setattr(pipe, "ask", lambda q, images, channels=None: (
        asked.append((q, images)), done.set()))
    yield pipe, asked, done, order
    pipe.close()


def states(pipe):
    seen = []
    while not pipe.events.empty():
        seen.append(pipe.events.get()[1])
    return seen


def test_the_microphone_does_not_wait_for_the_screenshot(rig, monkeypatch):
    pipe, asked, done, order = rig
    release = threading.Event()

    def slow():
        release.wait(5)
        return Path("shot.jpg")
    monkeypatch.setattr(pipe.shots, "capture", slow)
    pipe.trigger("ask_screen", True)
    assert order == ["mic"]                  # recording while the capture still runs
    pipe.trigger("ask_screen", False)        # released before the picture is ready
    assert not done.wait(0.1)
    release.set()
    assert done.wait(5)
    assert asked == [("what is this", [Path("shot.jpg")])]
    assert "listening (screenshot captured)" not in states(pipe)  # key already up


def test_the_note_appears_once_there_is_a_picture(rig, monkeypatch):
    pipe, *_ = rig
    monkeypatch.setattr(pipe.shots, "capture", lambda: Path("shot.jpg"))
    pipe.trigger("ask_screen", True)
    time.sleep(0.2)
    assert states(pipe) == ["listening", "listening (screenshot captured)"]


@pytest.mark.parametrize("failure", [lambda: None, lambda: 1 / 0])
def test_a_failed_screenshot_is_not_claimed_and_the_question_still_goes(rig, monkeypatch, failure):
    pipe, asked, done, _ = rig
    monkeypatch.setattr(pipe.shots, "capture", failure)
    pipe.trigger("ask_screen", True)
    time.sleep(0.2)
    assert states(pipe) == ["listening"]
    pipe.trigger("ask_screen", False)
    assert done.wait(5)
    assert asked == [("what is this", None)]
