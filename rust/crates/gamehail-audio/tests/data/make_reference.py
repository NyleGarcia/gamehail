"""What the Python daemon produces, for the Rust tests to compare against.

Run from the repository root (CPU only, plays nothing):
    nice -n 19 .venv/bin/python rust/crates/gamehail-audio/tests/data/make_reference.py

Writes beside this file: mel.json (Whisper features), phonemes.json (Kokoro and piper
G2P), kokoro.json (length and level of synthesised sentences), commands/*.wav (16 kHz
spoken commands) and transcripts.json (what gamehail.stt makes of them).
"""

import json
import sys
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
sys.path.insert(0, str(ROOT / "src"))

from faster_whisper import WhisperModel  # noqa: E402
from faster_whisper.feature_extractor import FeatureExtractor  # noqa: E402
from piper.phonemize_espeak import EspeakPhonemizer  # noqa: E402

from gamehail import gamemodules, kokoro, stt  # noqa: E402
from gamehail.config import SttConfig  # noqa: E402

SENTENCES = [
    "Ready.",
    "Ouratite spawns on the surfaces of Hurston, Arial and Aberdeen.",
    "The cheapest FS-9 LMG is 7,029 Ay U E C at Guns Checkmate on Checkmate Station in Pyro.",
    'Hello, world: 7,029 of "Cutlass Black" (new) — ok?',
    "It is 1.5 S C U; that's £30, not $30!",
    "Wait… Quantainium isn't stable -- fly slowly",
]
# Long enough to be cut into batches: more than 510 phonemes.
LONG = " ".join(SENTENCES[1:3] * 4)
COMMANDS = {
    "quantainium": "Where can I mine Quantainium near microTech?",
    "ouratite": "What is the sell price of Ouratite?",
    "pouchweed": "Where does Pouchweed grow?",
    "fs9": "Where can I buy the FS-9 LMG?",
    "sadaryx": "Which moons have Sadaryx, and what does it sell for?",
}


def level(pcm: np.ndarray) -> dict:
    x = pcm.astype(np.float64) / 32768
    return {"samples": len(x), "peak": round(float(abs(x).max()), 4),
            "rms": round(float(np.sqrt((x**2).mean())), 5)}


def dump(name: str, data) -> None:
    (HERE / name).write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n")


t = np.arange(8000) / 16000
gain = np.where(np.arange(8000) < 4000, 0.5, 0.05)
chirp = (gain * np.sin(2 * np.pi * (200 + 3000 * t) * t)).astype(np.float32)
mel = FeatureExtractor()(chirp)
(HERE / "mel.json").write_text(json.dumps([round(float(v), 5) for v in mel.ravel()]) + "\n")

engine = kokoro.KokoroEngine("int8", 4)
levels = {}
for voice in ("af_heart", "bm_george"):
    for text in [*SENTENCES, LONG]:
        pcm = np.frombuffer(engine.synth(text, voice), dtype=np.int16)
        levels.setdefault(voice, {})[text] = level(pcm)
dump("kokoro.json", levels)

tokenizer, piper = engine._model.tokenizer, EspeakPhonemizer()
dump("phonemes.json", {
    "kokoro": {lang: {s: " ".join(tokenizer.phonemize(s, lang).split()) for s in SENTENCES}
               for lang in ("en-us", "en-gb")},
    "piper": {voice: {s: "".join("".join(p) for p in piper.phonemize(voice, s))
                      for s in SENTENCES}
              for voice in ("en-us", "en-gb-x-rp")},
})

(HERE / "commands").mkdir(exist_ok=True)
module = gamemodules.discover()["star-citizen"]
transcriber = stt.Transcriber(SttConfig(device="cpu", vocabulary=list(module.vocabulary)))
transcriber._model = WhisperModel("small.en", device="cpu", compute_type="int8", cpu_threads=4)
transcripts = {}
for voice in ("af_heart", "am_michael"):
    for key, text in COMMANDS.items():
        pcm = np.frombuffer(engine.synth(text, voice), dtype=np.int16).astype(np.float32)
        at = np.linspace(0, len(pcm) - 1, int(len(pcm) * 16000 / kokoro.SAMPLE_RATE))
        out = np.interp(at, np.arange(len(pcm)), pcm).astype(np.int16)
        name = f"{key}-{voice}"
        with wave.open(str(HERE / "commands" / f"{name}.wav"), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(16000)
            w.writeframes(out.tobytes())
        transcripts[name] = {"spoken": text,
                             "python": transcriber.transcribe(out.astype(np.float32) / 32768)}
dump("transcripts.json", {"prompt": transcriber.initial_prompt, "commands": transcripts})
