"""Push-to-talk microphone capture."""

from __future__ import annotations

import logging
import threading
import time

import numpy as np

log = logging.getLogger(__name__)

# How fast the level falls after a peak, and how long the last block counts as live.
LEVEL_HALF_LIFE_S = 0.06
LEVEL_STALE_S = 0.5


class Recorder:
    """Records mono float32 audio between :meth:`start` and :meth:`stop`.

    Uses sounddevice (PortAudio -> PipeWire). Frames are appended from the audio
    callback thread, so the buffer list is guarded by a lock.
    """

    def __init__(self, samplerate: int = 16000, max_seconds: float = 30.0,
                 device: str | int | None = None):
        self.samplerate = samplerate
        self.device = device or None
        self.max_frames = int(samplerate * max_seconds)
        self._frames: list[np.ndarray] = []
        self._lock = threading.Lock()
        self._stream = None
        self._level = 0.0
        self._level_at = 0.0  # monotonic time of the block it came from

    def start(self) -> None:
        import sounddevice as sd

        if self._stream is not None:
            return
        with self._lock:
            self._frames = []
        self._level = self._level_at = 0.0

        self._stream = sd.InputStream(
            samplerate=self.samplerate, channels=1, dtype="float32",
            callback=self._on_audio, device=self.device,
        )
        self._stream.start()

    def _on_audio(self, indata, _frames, _time, status) -> None:
        """Realtime callback: keep the block, note how loud it was, get out."""
        if status:
            log.debug("audio status: %s", status)
        with self._lock:
            self._frames.append(indata.copy())
        # An exception here would end the recording, and the meter is not worth that.
        try:
            peak = max(float(indata.max()), -float(indata.min()))
            fall = 0.5 ** (len(indata) / self.samplerate / LEVEL_HALF_LIFE_S)
            self._level = max(peak, self._level * fall)
            self._level_at = time.monotonic()
        except Exception:  # noqa: BLE001
            self._level = 0.0

    def stop(self) -> np.ndarray:
        """Stop recording and return the captured mono waveform (may be empty)."""
        stream, self._stream = self._stream, None
        if stream is not None:
            stream.stop()
            stream.close()
        with self._lock:
            frames = self._frames
            self._frames = []
        if not frames:
            return np.zeros(0, dtype="float32")
        audio = np.concatenate(frames, axis=0).reshape(-1)
        return audio[: self.max_frames]

    @property
    def active(self) -> bool:
        return self._stream is not None

    @property
    def level(self) -> float | None:
        """How loud the microphone is right now, 0..1; None while not recording.

        The peak of the latest audio, falling off quickly, so a reader polling slower
        than the audio arrives does not miss a syllable. Zero when no audio arrives.
        """
        if not self.active:
            return None
        if time.monotonic() - self._level_at > LEVEL_STALE_S:
            return 0.0
        return min(1.0, self._level)


def input_devices() -> list[str]:
    """Names of every capture-capable device PortAudio can see."""
    try:
        import sounddevice as sd

        return [
            d["name"] for d in sd.query_devices()
            if d.get("max_input_channels", 0) > 0
        ]
    except Exception as exc:  # noqa: BLE001 - audio stack may be absent
        log.warning("could not enumerate input devices: %s", exc)
        return []
