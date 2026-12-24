"""Kokoro speech: a local neural voice kept loaded, on the CPU, with a thread cap.

piper is started afresh for every sentence and spreads over every core it finds (5-8 CPU
seconds per short answer here). Kokoro's int8 model stays in memory (~390 MB), costs
nothing while idle and about 1 CPU second per short answer on 4 threads. It never uses
the GPU: that belongs to the game.

Each voice is a small `<name>.kokoro` file in the voices directory, so everything that
handles voices as paths - config, per-channel overrides, the settings window - treats
them like piper's `.onnx` files.
"""

from __future__ import annotations

import logging
import threading
import urllib.request
from pathlib import Path

import numpy as np

log = logging.getLogger(__name__)

SUFFIX = ".kokoro"
SAMPLE_RATE = 24000
BASE = "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0"
MODELS = {"int8": "kokoro-v1.0.int8.onnx", "full": "kokoro-v1.0.onnx"}
VOICES_FILE = "voices-v1.0.bin"

# First letter: a = American, b = British. Second: f / m.
VOICES = (
    "af_alloy", "af_aoede", "af_bella", "af_heart", "af_jessica", "af_kore", "af_nicole",
    "af_nova", "af_river", "af_sarah", "af_sky", "am_adam", "am_echo", "am_eric",
    "am_fenrir", "am_liam", "am_michael", "am_onyx", "am_puck", "am_santa", "bf_alice",
    "bf_emma", "bf_isabella", "bf_lily", "bm_daniel", "bm_fable", "bm_george", "bm_lewis",
)


def is_kokoro(voice: Path | None) -> bool:
    return voice is not None and Path(voice).suffix == SUFFIX


def model_dir() -> Path:
    from .voices import voices_dir

    return voices_dir() / "kokoro"


def download(precision: str = "int8", timeout: float = 60.0) -> list[Path]:
    """Fetch the model and voice data, then list every voice. Skips what is on disk."""
    dest = model_dir()
    dest.mkdir(parents=True, exist_ok=True)
    for name in (MODELS[precision], VOICES_FILE):
        target = dest / name
        if target.is_file() and target.stat().st_size > 0:
            continue
        log.info("downloading %s", name)
        tmp = target.with_suffix(target.suffix + ".part")
        try:
            with urllib.request.urlopen(f"{BASE}/{name}", timeout=timeout) as response, \
                    tmp.open("wb") as out:
                while chunk := response.read(1 << 16):
                    out.write(chunk)
        except OSError:
            tmp.unlink(missing_ok=True)
            raise
        tmp.replace(target)
    markers = [dest.parent / f"{voice}{SUFFIX}" for voice in VOICES]
    for marker in markers:
        marker.write_text("Kokoro voice; the model is in kokoro/ beside this file.\n")
    return markers


class KokoroEngine:
    """Loads the model on first use and keeps it."""

    def __init__(self, precision: str = "int8", threads: int = 4):
        self.precision = precision
        self.threads = threads
        self._model = None
        self._lock = threading.Lock()

    def _load(self):
        import onnxruntime as ort
        from kokoro_onnx import Kokoro

        # Logs a harmless "words count mismatch" for every sentence with initials in it.
        logging.getLogger("phonemizer").setLevel(logging.ERROR)

        options = ort.SessionOptions()
        options.intra_op_num_threads = max(1, self.threads)
        options.inter_op_num_threads = 1
        # Without this the pool busy-waits between operators, burning the game's cores.
        options.add_session_config_entry("session.intra_op.allow_spinning", "0")
        session = ort.InferenceSession(
            str(model_dir() / MODELS[self.precision]), options,
            providers=["CPUExecutionProvider"],
        )
        log.info("kokoro %s loaded on cpu, %d threads", self.precision, self.threads)
        return Kokoro.from_session(session, str(model_dir() / VOICES_FILE))

    def synth(self, text: str, voice: str, length_scale: float | None = None) -> bytes:
        """16-bit mono PCM at SAMPLE_RATE."""
        with self._lock:
            if self._model is None:
                self._model = self._load()
            # length_scale is piper's "longer is slower"; kokoro wants a speed.
            speed = min(2.0, max(0.5, 1.0 / (length_scale or 1.0)))
            samples, _rate = self._model.create(
                text, voice=voice, speed=speed,
                lang="en-gb" if voice.startswith("b") else "en-us",
            )
        return (np.clip(samples, -1.0, 1.0) * 32767).astype(np.int16).tobytes()
