"""Speech samples played in this process: the voice preview and the channel test of the
Python daemon, and of a settings window opened without any engine.

An attached UI never imports this module. Its samples are made by the engine (`say` in the
control protocol), because making one needs a loaded voice model.
"""

from __future__ import annotations

import logging
import subprocess
import threading
from pathlib import Path

from .config import TtsChannel, TtsConfig, replace
from .engine_client import EngineError, SampleResult
from .tts import Speaker

log = logging.getLogger(__name__)


class _Sample(Speaker):
    """A few sentences on one channel that can be stopped at any point."""

    def __init__(self, cfg: TtsConfig, channel: TtsChannel, kokoro=None):
        super().__init__(replace(cfg, channels=[channel], enabled=True))
        self._kokoro = kokoro
        self.played = False

    def play(self, sentences: list[str]) -> SampleResult:
        for sentence in sentences:
            if self._stop.is_set():
                break
            try:
                self._say(sentence, (self.cfg.channels[0].name,))
            except Exception:  # noqa: BLE001 - reported as "made no sound"
                log.exception("voice sample failed")
                break
        return SampleResult(self.played, self._stop.is_set())

    def stop(self) -> None:
        self._stop.set()  # before the kill: a player started after it stops itself
        self.cancel()

    def _fallback_voice(self) -> Path | None:
        return None  # a sample in some other voice would be a lie

    def _render(self, text: str, voice: Path) -> tuple[bytes, int]:
        pcm, rate = super()._render(text, voice)
        return (b"" if self._stop.is_set() else pcm), rate

    def _feed(self, proc: subprocess.Popen, pcm: bytes) -> None:
        if self._stop.is_set():
            proc.kill()
            return
        self.played = True
        super()._feed(proc, pcm)


class SamplePlayer:
    """Plays one sample at a time; starting another stops the one before it."""

    def __init__(self):
        self._lock = threading.Lock()
        self._current: _Sample | None = None
        self._kokoro = None  # kept between samples, or each would load the model again

    def say(self, cfg: TtsConfig, sentences: list[str], *, target: str = "default",
            app_name: str = "gamehail-preview", volume: float = 1.0, voice: str = "",
            length_scale: float | None = None, peak: float | None = None,
            kokoro=None) -> SampleResult:
        """Speak and wait for the end. `kokoro` is a loaded engine to share, if any."""
        channel = TtsChannel("preview", target, app_name, volume,
                             Path(voice) if voice else None)
        changes = {k: v for k, v in (("length_scale", length_scale), ("peak", peak))
                   if v is not None}
        sample = _Sample(replace(cfg, **changes), channel)
        if reason := sample.unavailable_reason:
            raise EngineError(reason)
        self.stop()
        with self._lock:
            sample._kokoro = kokoro or self._kokoro
            self._current = sample
        try:
            return sample.play(sentences)
        finally:
            with self._lock:
                if self._current is sample:
                    self._current, self._kokoro = None, sample._kokoro

    def stop(self) -> None:
        with self._lock:
            sample, self._current = self._current, None
            if sample is not None:
                self._kokoro = sample._kokoro
        if sample is not None:
            sample.stop()

    def release(self) -> None:
        """Stop, and let go of the ~390 MB a loaded Kokoro takes."""
        self.stop()
        self._kokoro = None
