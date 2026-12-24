"""Timing probe for "ort + an ONNX Whisper" as an STT route. NOT a transcriber.

Runs the three graphs of onnx-community/whisper-small.en the way a greedy decode would for
one push-to-talk command with the vocabulary prompt: one encoder pass over the 30 s window,
one decoder pass over a 224-token prefix (prompt + start tokens), then 14 cached steps.
Inputs are random, so there is no transcript: the point is the cost of the passes on the
same ONNX Runtime the `ort` crate links (1.31), and the memory of holding the sessions.

uv run --no-project --python 3.12 --with onnxruntime==1.31.0 --with numpy python py_onnx_whisper_probe.py int8|fp32enc [threads]
"""
import resource, sys, time
from pathlib import Path
import numpy as np, onnxruntime as ort

variant = sys.argv[1] if len(sys.argv) > 1 else "int8"
threads = int(sys.argv[2]) if len(sys.argv) > 2 else 4
D = Path(__file__).parent / ".models/onnx-whisper-small.en"
cpu = lambda: sum(resource.getrusage(resource.RUSAGE_SELF)[:2])
hwm = lambda: next(int(l.split()[1]) / 1024 for l in open("/proc/self/status") if l.startswith("VmHWM"))
o = ort.SessionOptions(); o.intra_op_num_threads = threads; o.inter_op_num_threads = 1
o.add_session_config_entry("session.intra_op.allow_spinning", "0")
t0 = time.time()
enc = ort.InferenceSession(str(D / ("encoder_model.onnx" if variant == "fp32enc" else "encoder_model_int8.onnx")), o, providers=["CPUExecutionProvider"])
dec = ort.InferenceSession(str(D / "decoder_model_int8.onnx"), o, providers=["CPUExecutionProvider"])
past = ort.InferenceSession(str(D / "decoder_with_past_model_int8.onnx"), o, providers=["CPUExecutionProvider"])
load = time.time() - t0

def once():
    mel = np.random.randn(1, 80, 3000).astype(np.float32)
    hidden = enc.run(None, {"input_features": mel})[0]
    ids = np.random.randint(0, 50000, (1, 224), dtype=np.int64)
    out = dec.run(None, {"input_ids": ids, "encoder_hidden_states": hidden})
    names = [x.name for x in dec.get_outputs()]
    present = dict(zip(names[1:], out[1:]))
    for _ in range(14):
        feed = {"input_ids": np.random.randint(0, 50000, (1, 1), dtype=np.int64)}
        for i in past.get_inputs():
            if i.name.startswith("past_key_values"):
                feed[i.name] = present[i.name.replace("past_key_values", "present")]
        res = past.run(None, feed)
        for n, v in zip([x.name for x in past.get_outputs()][1:], res[1:]):
            present[n] = v

once()
walls, cpus = [], []
for _ in range(4):
    t, c = time.time(), cpu(); once(); walls.append(time.time() - t); cpus.append(cpu() - c)
print(f"onnxruntime {ort.__version__} whisper-small.en {variant} t{threads}: load {load:.2f}s  "
      f"wall {sorted(walls)[1]:.2f}s  cpu {sorted(cpus)[1]:.2f}s  rss-peak {hwm():.0f}MiB  (random input, no transcript)")
