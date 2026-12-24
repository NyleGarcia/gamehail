"""Python reference for the TTS spike: gamehail.kokoro as the daemon runs it (int8, 4 threads)."""
import json, resource, sys, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src"))
from gamehail import kokoro

sentences = list(json.load(open(Path(__file__).parent / "wav" / "phonemes.json")).keys())
engine = kokoro.KokoroEngine("int8", int(sys.argv[1]) if len(sys.argv) > 1 else 4)
cpu = lambda: sum(resource.getrusage(resource.RUSAGE_SELF)[:2])
t = time.time(); engine.synth("Ready.", "af_heart"); print(json.dumps({"event": "load", "load_s": round(time.time() - t, 3)}))
for p in range(2):
    for i, s in enumerate(sentences):
        t, c = time.time(), cpu()
        pcm = engine.synth(s, "af_heart")
        hwm = next(int(l.split()[1]) / 1024 for l in open("/proc/self/status") if l.startswith("VmHWM"))
        print(json.dumps({"event": "synth", "pass": p, "wav": f"af_heart-{i}", "audio_s": round(len(pcm) / 48000, 2),
                          "wall_s": round(time.time() - t, 3), "cpu_s": round(cpu() - c, 2), "hwm_mib": round(hwm), "vram_mib": 0}))
