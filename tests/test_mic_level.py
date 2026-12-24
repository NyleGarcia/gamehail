"""The recorder's level reading. No audio device is opened: blocks are handed in."""

from __future__ import annotations

import sys
from types import SimpleNamespace

import numpy as np
import pytest

from gamehail.capture import audio
from gamehail.capture.audio import Recorder

BLOCK = 512


@pytest.fixture
def clock(monkeypatch):
    now = SimpleNamespace(t=100.0)
    monkeypatch.setattr(audio.time, "monotonic", lambda: now.t)
    return now


@pytest.fixture
def recorder(monkeypatch, clock):
    class Stream:
        def __init__(self, **kwargs):
            self.callback = kwargs["callback"]

        start = stop = close = lambda self: None

    monkeypatch.setitem(sys.modules, "sounddevice", SimpleNamespace(InputStream=Stream))
    return Recorder(16000)


def feed(recorder, peak, blocks=1):
    for _ in range(blocks):
        data = np.zeros((BLOCK, 1), dtype="float32")
        data[7] = -peak
        recorder._stream.callback(data, BLOCK, None, None)


def test_there_is_no_level_unless_recording(recorder):
    assert recorder.level is None
    recorder.start()
    assert recorder.level == 0.0  # open, nothing arrived yet
    feed(recorder, 0.5)
    assert recorder.level == pytest.approx(0.5)
    assert recorder.stop().size == BLOCK
    assert recorder.level is None


def test_a_peak_between_two_readings_is_still_seen_and_then_fades(recorder):
    recorder.start()
    feed(recorder, 0.5)
    feed(recorder, 0.0)
    assert 0.2 < recorder.level < 0.5
    feed(recorder, 0.0, blocks=20)
    assert recorder.level < 0.001


def test_a_new_recording_does_not_start_with_the_old_level(recorder):
    recorder.start()
    feed(recorder, 0.9)
    recorder.stop()
    recorder.start()
    assert recorder.level == 0.0


def test_a_microphone_that_stops_delivering_reads_as_silent(recorder, clock):
    recorder.start()
    feed(recorder, 0.5)
    clock.t += 1
    assert recorder.level == 0.0


def test_the_meter_cannot_break_the_recording(recorder, monkeypatch):
    recorder.start()

    def broken():
        raise RuntimeError("clock")

    monkeypatch.setattr(audio.time, "monotonic", broken)
    feed(recorder, 0.5, blocks=2)
    assert recorder.stop().size == 2 * BLOCK
