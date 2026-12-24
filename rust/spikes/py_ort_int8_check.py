"""Is the slow int8 Kokoro an onnxruntime version matter? Run under several versions:
uv run --no-project --with onnxruntime==<v> --with numpy python rust/spikes/py_ort_int8_check.py"""
import json, resource, sys, time
from pathlib import Path
import numpy as np, onnxruntime as ort
here = Path(__file__).parent
K = Path.home() / ".local/share/gamehail/voices/kokoro"
v = np.load(K / "voices-v1.0.bin")["af_heart"]
vocab = json.load(open(here / "wav/kokoro_vocab.json"))
ph = json.load(open(here / "wav/phonemes.json"))["Ouratite spawns on the surfaces of Hurston, Arial and Aberdeen."]["en-us"]
toks = [0] + [vocab[c] for c in ph if c in vocab] + [0]
cpu = lambda: sum(resource.getrusage(resource.RUSAGE_SELF)[:2])
o = ort.SessionOptions(); o.intra_op_num_threads = 4; o.inter_op_num_threads = 1
o.add_session_config_entry("session.intra_op.allow_spinning", "0")
s = ort.InferenceSession(str(K / "kokoro-v1.0.int8.onnx"), o, providers=["CPUExecutionProvider"])
inp = {"tokens": np.array([toks], dtype=np.int64), "style": v[len(toks) - 3], "speed": np.array([1.0], dtype=np.float32)}
s.run(None, inp)
t, c = time.time(), cpu(); a = s.run(None, inp)[0]
print(f"onnxruntime {ort.__version__} int8: wall {time.time()-t:.3f}s cpu {cpu()-c:.2f}s for {a.size/24000:.2f}s audio")
