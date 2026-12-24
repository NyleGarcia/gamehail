# Dependency spikes

Throwaway programs that produced the numbers in
[docs/plans/specs/rust-port.md](../../docs/plans/specs/rust-port.md). Not part of the
gamehail workspace; nothing here ships. Raw results are in `out/` (git-ignored), models in
`.models/` (git-ignored, about 1.5 GB), test audio in `wav/`.

| program | what it measures |
|---|---|
| `stt-whisper` | whisper.cpp via whisper-rs, CPU and Vulkan (`--features vulkan`, `--gpu`) |
| `stt-ct2` | CTranslate2 via ct2rs-sys, CPU int8, with the faster-whisper model directory |
| `tts-kokoro` | Kokoro int8 via `ort`, G2P via espeak-rs, compared with kokoro-onnx's phonemes |
| `tts-kokoro --bin piper` | a piper voice via `ort`, without the `piper` executable |
| `py_reference.py`, `py_tts_reference.py` | the Python daemon's own engines on the same input |
| `py_ort_int8_check.py` | int8 Kokoro on a given onnxruntime version |
| `py_onnx_whisper_probe.py` | cost of an ONNX Whisper's passes (random input, no transcript) |
| `wav/make_wavs.py` | synthesises the test commands with the installed Kokoro voices |
| `summarise.py` | medians from the JSONL the programs print |

Everything was run as `nice -n 19 ionice -c3 ...` with the game running. Nothing here plays
audio or opens the microphone.

```sh
cd rust/spikes
nice -n 19 cargo build --release -j 6 -p stt-ct2 --no-default-features --features dnnl,openmp
nice -n 19 target/release/stt-ct2 .models/fw-small.en --threads 4 \
    --vocab-toml ../../src/gamehail/games/star-citizen.toml wav/*.wav > out/ct2.jsonl
python3 summarise.py out/ct2.jsonl
```

`.models/fw-small.en` is the Hugging Face snapshot of `Systran/faster-whisper-small.en`
(symlinks) plus a `preprocessor_config.json`. The Vulkan build needs the Vulkan headers,
which this machine does not have installed: `VULKAN_SDK` pointed at a directory holding
`include/` from KhronosGroup/Vulkan-Headers v1.4.363 and `lib/libvulkan.so` (a symlink to
the system loader).
