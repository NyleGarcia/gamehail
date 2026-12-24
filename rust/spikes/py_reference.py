"""Python reference for the STT spike: faster-whisper exactly as gamehail.stt runs it.

nice -n 19 .venv/bin/python rust/spikes/py_reference.py cuda|cpu [threads] wav...
"""
import json, os, resource, subprocess, sys, time, wave
from pathlib import Path
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src"))
from gamehail import gamemodules, stt
from gamehail.config import SttConfig

device, wavs = sys.argv[1], sys.argv[2:]
threads = 0
if wavs and wavs[0].isdigit():
    threads, wavs = int(wavs[0]), wavs[1:]

def cpu(): 
    r = resource.getrusage(resource.RUSAGE_SELF); return r.ru_utime + r.ru_stime
def rss():
    for l in open("/proc/self/status"):
        if l.startswith("VmRSS:"): return int(l.split()[1]) / 1024
def hwm():
    for l in open("/proc/self/status"):
        if l.startswith("VmHWM:"): return int(l.split()[1]) / 1024
def vram():
    out = subprocess.run(["nvidia-smi", "--query-compute-apps=pid,used_memory", "--format=csv,noheader,nounits"],
                         capture_output=True, text=True).stdout
    return sum(int(l.split(",")[1]) for l in out.splitlines() if l.split(",")[0].strip() == str(os.getpid()))

module = gamemodules.discover()["star-citizen"]
cfg = SttConfig(device=device, vocabulary=list(module.vocabulary))
t = stt.Transcriber(cfg)
if threads:
    from faster_whisper import WhisperModel
    t0, c0 = time.time(), cpu()
    t._model = WhisperModel(cfg.model, device="cpu", compute_type="int8", cpu_threads=threads)
else:
    t0, c0 = time.time(), cpu()
    t.warmup()
print(json.dumps({"event": "load", "device": t._device, "load_s": round(time.time() - t0, 3),
                  "load_cpu_s": round(cpu() - c0, 2), "rss_mib": round(rss()), "vram_mib": vram()}))
for p in range(2):
    for w in wavs:
        with wave.open(w) as f:
            audio = np.frombuffer(f.readframes(f.getnframes()), dtype=np.int16).astype(np.float32) / 32768
        t0, c0 = time.time(), cpu()
        text = t.transcribe(audio)
        print(json.dumps({"event": "transcribe", "pass": p, "wav": Path(w).name, "wall_s": round(time.time() - t0, 3),
                          "cpu_s": round(cpu() - c0, 2), "rss_mib": round(rss()), "hwm_mib": round(hwm()),
                          "vram_mib": vram(), "text": text}))
