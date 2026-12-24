"""Synthesise the spike's test commands with the installed Kokoro voices (CPU only).

Run: nice -n 19 uv run python rust/spikes/wav/make_wavs.py
Writes 16 kHz mono s16 wavs beside this file, plus phonemes.json: the phoneme string
kokoro-onnx (espeak-ng via phonemizer) produced for each TTS test sentence, which the Rust
TTS spike compares its own G2P against.
"""
import json, sys, wave
from pathlib import Path
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "src"))
from gamehail import kokoro

HERE = Path(__file__).parent
COMMANDS = {
    "laranite": "What is the sell price of laranite at Area 18?",
    "quantanium": "Where can I mine quantanium near microTech?",
    "cutlass": "How much cargo fits in a Cutlass Black?",
}
TTS_SENTENCES = [
    "Ouratite spawns on the surfaces of Hurston, Arial and Aberdeen.",
    "The cheapest FS-9 LMG is 7,029 Ay U E C at Guns Checkmate on Checkmate Station in Pyro.",
    "Ready.",
]

def resample(pcm: np.ndarray, src: int, dst: int) -> np.ndarray:
    n = int(len(pcm) * dst / src)
    x = np.linspace(0, len(pcm) - 1, n)
    return np.interp(x, np.arange(len(pcm)), pcm.astype(np.float32)).astype(np.int16)

engine = kokoro.KokoroEngine("int8", 4)
for voice in ("af_heart", "am_michael"):
    for key, text in COMMANDS.items():
        pcm = np.frombuffer(engine.synth(text, voice), dtype=np.int16)
        out = resample(pcm, kokoro.SAMPLE_RATE, 16000)
        with wave.open(str(HERE / f"{key}-{voice}.wav"), "wb") as w:
            w.setnchannels(1); w.setsampwidth(2); w.setframerate(16000)
            w.writeframes(out.tobytes())
        print(f"{key}-{voice}.wav {len(out)/16000:.2f}s")

tok = engine._model.tokenizer
phon = {}
for s in TTS_SENTENCES:
    phon[s] = {"en-us": tok.phonemize(s, "en-us"), "en-gb": tok.phonemize(s, "en-gb")}
(HERE / "phonemes.json").write_text(json.dumps(phon, ensure_ascii=False, indent=2))
(HERE / "commands.json").write_text(json.dumps(COMMANDS, indent=2))
