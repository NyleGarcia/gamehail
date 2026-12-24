---
title: Rust port
tags: [plans, spec, rust]
updated: 2026-12-23
status: active
---

# Rust port

A headless daemon, `gamehaild`, that can replace the Python daemon's engine without
anything else changing: same config files, same game module TOMLs, same control socket,
so the Stream Deck plugin works against it unmodified. Python stays the running product
and the default until you decide to switch.

Code is in `rust/`. Phase 1 is written and runs end to end on a private socket; what was
checked, and what was not, is in [Phase 1 result](#phase-1-result). `rust/spikes/` holds the
dependency spikes that produced the numbers below.

## Scope

**Phase 1** (this spec):

- `gamehaild run`: config layering, game modules, control socket, microphone capture,
  speech-to-text, the `claude` backend with its recovery rules, text-to-speech and
  playback fan-out, screenshots.
- One addition to the socket protocol: `subscribe`, an event stream, so a UI can attach
  later.
- `gamehaild ask`, `ctl`, `events`, `games`, `channels`, `say` for testing without the deck.

**Not in phase 1:** the Qt overlay, tray and settings window (they stay Python), evdev
hotkeys, voice downloads, writing config. See [Phase 2](#phase-2).

**Never touched by the port:** `src/gamehail/` and the deck plugin. The Python tests stay
the description of behaviour; each is ported, not replaced.

## Crate map

```
rust/
  Cargo.toml              workspace, shared dependency versions, lints (unsafe forbidden)
  rust-toolchain.toml     1.99.0, as in starorg-codex
  crates/
    gamehail-control/     no audio, no models, no claude
      config.rs           the layered TOML config            <- config.py
      games.rs            game modules, merge, detection     <- gamemodules.py
      protocol.rs         commands, replies, events          <- ipc.py
      events.rs           event bus for subscribers          <- the Queue in pipeline.py
      server.rs           socket server + the Engine trait   <- ipc.ControlServer
      client.rs           send, subscribe                    <- ipc.send, cli.cmd_ctl
      paths.rs            XDG locations
    gamehail-audio/       depends on gamehail-control for config types only
      capture.rs          push-to-talk recording             <- capture/audio.py
      stt.rs              Transcriber, vocabulary prompt     <- stt.py
      text.rs             sentences, markup, respelling      <- tts.py
      synth.rs            Kokoro, piper, G2P, fallback       <- kokoro.py, tts.py
      playback.rs         peak limiter, player fan-out       <- tts.py
      speaker.rs          streaming speech queue             <- tts.Speaker
      voices.rs           installed voices                   <- voices.py, kokoro.py
    gamehaild/            the binary
      backend.rs          claude child, MCP recovery         <- backends/claude_cli.py
      pipeline.rs         implements Engine, publishes events <- pipeline.py
      screen.rs           spectacle + ffmpeg                 <- capture/screen.py
      main.rs             arguments and wiring               <- cli.py
  spikes/                 not in the workspace; see its README
```

Design decisions that the skeleton fixes:

- **Threads and blocking IO, no async runtime.** The Python daemon is threads and queues,
  and the load is a few local clients and one `claude` child.
- **The socket knows an `Engine` trait, not the pipeline.** `server.rs` is tested with a
  fake engine, as `tests/test_ipc.py` uses `FakePipeline`.
- **Players and the recorder are external commands** (`pw-play`, `pw-record`), as today.
  Tests substitute fake commands, so no test can reach a real device.
- **Bundled game modules are compiled in** from `src/gamehail/games/*.toml`
  (`include_str!`), so both daemons answer from the same files and the binary needs no
  data directory for them.
- **The backend calls back per chunk** instead of returning an iterator, which keeps the
  reader thread, the retry and the lock inside the backend.

### The `subscribe` command

```
-> {"cmd": "subscribe"}
<- {"ok": true, "subscribed": true, "state": "idle", "game": "star-citizen", ...status}
<- {"kind": "status", "payload": "listening"}
<- {"kind": "answer", "payload": ""}
<- {"kind": "append", "payload": "Laranite sells"}
...
```

One JSON object per line. `kind` and `payload` are the `(kind, payload)` tuples the Python
pipeline puts on its queue: `status`, `answer`, `append`, `hide`, `move_overlay`,
`show_last`, `quit`. The first line is an ordinary reply carrying the status snapshot, so
a client starts from a known state. A subscriber more than 4096 events behind is
disconnected rather than allowed to stall the pipeline; it reconnects and gets a new
snapshot. Every other command still gets exactly one reply line.

## Dependency spike

Machine: RTX 5080, 32 threads, clang and cmake, no CUDA toolkit, no system ONNX Runtime,
no Vulkan headers, no system espeak-ng. Everything ran as `nice -n 19 ionice -c3` with
Star Citizen running (load average 6 to 15), so wall times are pessimistic and comparable
with each other, not with an idle machine. Nothing was played and the microphone was
never opened.

Test audio: six commands of 2.1 to 3.2 s ("What is the sell price of laranite at Area
18?", "Where can I mine quantanium near microTech?", "How much cargo fits in a Cutlass
Black?") synthesised with Kokoro `af_heart` and `am_michael`, resampled to 16 kHz. All
runs used the Star Citizen vocabulary as the initial prompt (59 or 60 of 2,463 terms fit
the 220-token budget, depending on the tokenizer). Times are the median of the second
pass over four clips.

### Speech-to-text, Whisper small.en

| option | builds here | load | first call | per command | CPU s | RSS | VRAM | prompt |
|---|---|---|---|---|---|---|---|---|
| **Python today**: faster-whisper, CUDA float16 | n/a | 0.76 s | 0.50 s | 0.04 s | 0.67 | 921 MiB | 836 to 850 MiB | yes |
| Python, faster-whisper CPU int8, 4 threads | n/a | 0.38 s | 0.51 s | 0.44 s | 2.70 | 676 MiB | 0 | yes |
| **ct2rs-sys, CPU int8, oneDNN, 4 threads** | yes, 3 min 46 s | 0.41 s | 0.47 s | **0.41 s** | 1.62 | 558 MiB | **0** | yes |
| ct2rs-sys, CPU int8, oneDNN, 2 threads | yes | 0.26 s | 0.71 s | 0.65 s | 1.28 | 557 MiB | 0 | yes |
| ct2rs-sys, CPU int8, ruy (the crate default), 4 threads | yes | 0.32 s | 0.93 s | 0.89 s | 3.72 | 663 MiB | 0 | yes |
| ct2rs with CUDA | **no**: needs `nvcc` | | | | | | | |
| whisper-rs (whisper.cpp), CPU, 4 threads | yes, 1 min 12 s | 0.09 s | 1.97 s | 1.86 s | 7.32 | 919 MiB | 0 | yes |
| whisper-rs, CPU, 4 threads, `audio_ctx` 512 | yes | 0.11 s | 0.78 s | 0.76 s | 2.92 | 772 MiB | 0 | yes |
| whisper-rs, CPU, q5_1 quantised, 4 threads | yes | 0.06 s | 2.12 s | 2.13 s | 8.38 | 636 MiB | 0 | yes |
| whisper-rs, CPU, base.en, 4 threads | yes | 0.13 s | 0.63 s | 0.63 s | 2.46 | 479 MiB | 0 | yes |
| **whisper-rs, Vulkan** | yes, with headers fetched by hand | 0.20 s | 3.94 s | **0.05 s** | 0.04 | 320 MiB | 873 MiB | yes |
| whisper-rs, Vulkan, q5_1 | yes | 0.13 s | 4.63 s | 0.05 s | 0.03 | 435 MiB | 589 MiB | yes |
| whisper-rs, Vulkan, base.en | yes | 0.15 s | not measured cold | 0.03 s | 0.02 | 177 MiB | 430 MiB | yes |
| `ort` + ONNX Whisper int8 (probe only) | `ort` builds | 0.45 s | | 0.57 s | 1.73 | 1,553 MiB | 0 | by hand |

Notes on the rows:

- "RSS" for the Python rows is the test process, not the daemon.
- The Python "load" excludes interpreter start and imports.
- The ONNX Whisper row is a timing probe in Python on ONNX Runtime 1.31 (the version the
  `ort` crate links), with random input: one encoder pass, a 224-token decoder pass and 14
  cached steps. It produced **no transcript**. Its RSS is high because the encoder and the
  two decoder graphs each carry their own weights.
- whisper.cpp encodes the full 30 s window whatever the clip length, which is why its CPU
  rows do not get faster for a 2 s command. `audio_ctx` shortens the window, and it cost
  accuracy: at 512 the one clip that had "Laranite" right lost it, and at 256 "microTech"
  became "Microtech".

Transcripts, four clips:

| engine | laranite (two voices) | quantanium | Cutlass Black |
|---|---|---|---|
| Python faster-whisper (CUDA and CPU) | Laranite, Laranite | "Quantainium" | right |
| ct2rs-sys (both backends) | Laranite, Laranite | "Quantainium" | right |
| whisper.cpp small.en (CPU and Vulkan) | "larinite", Laranite | Quantanium | right |
| whisper.cpp base.en | "Laranit", "Laranit" | quantanium | right |
| any engine without the prompt | "larinite" | "microtech" lower case | "cutless" |

ct2rs-sys gives the same text as the Python daemon on every clip, which is expected: same
weights, same decoder. Four synthetic clips say nothing about accuracy on a real voice
over game noise.

**Vocabulary biasing** works in all three. whisper.cpp takes it as `initial_prompt` and
has its own tokenizer for the budget. ct2rs's high-level `Whisper` wrapper cannot do it,
and is wrong for English-only models besides (it always sends language and task tokens,
which `.en` models do not have, and it normalises the mel per frame instead of per clip).
The low-level `ct2rs_sys::Whisper::generate` takes the prompt tokens directly, so the port
owns three small pieces: the log-mel, the prompt layout
(`<|startofprev|>` + prompt + `<|startoftranscript|><|notimestamps|>`) and decoding.
`rust/spikes/stt-ct2/src/main.rs` has all three working in about 90 lines.

**Decision: CTranslate2 on the CPU (ct2rs-sys, oneDNN, int8, 4 threads).**

- It reads the model directory faster-whisper already downloaded. Nothing new to fetch.
- It gives the same transcripts as today.
- It uses **no VRAM**: 836 MiB back to the game.
- It costs about **0.37 s more per question** than CUDA (0.41 s against 0.04 s), and a
  burst of 1.6 CPU seconds across 4 threads per question against 0.67 today.

CUDA parity is **not reachable in Rust on this machine**: ct2rs needs the CUDA toolkit
(`nvcc`) to build. `ort` has a CUDA provider, which was not tried: it would need the CUDA
runtime libraries, and the only ones on this machine are the cuBLAS, cuDNN and nvrtc
wheels inside the Python venv. The GPU route that does work
is whisper.cpp on Vulkan: as fast as today, the same VRAM as today (873 MiB), a 4 s
shader warm-up on the first call of each start, and it needs `vulkan-headers` at build
time (not installed; the spike used a hand-fetched copy). If 0.4 s matters more to you
than 836 MiB of VRAM, that is the route, behind the same `Transcriber` trait. Both cannot
be the default, so this is your call; the skeleton assumes CPU.

Not spiked, so a risk for the audio worker: **voice activity detection**. faster-whisper
runs Silero VAD (`vad_filter=True`: threshold 0.5, 2 s minimum silence, 400 ms padding)
and CTranslate2 has none. Plan: run the same `silero_vad_v6.onnx` faster-whisper ships
(1.2 MB) through `ort`, which the crate links anyway for speech. Without it, a silent
recording can come back as an invented "Thank you."

### Text-to-speech

One sentence, "Ouratite spawns on the surfaces of Hurston, Arial and Aberdeen." (4.6 s of
audio), `af_heart`, 4 threads, thread spinning off:

| option | load | synth | CPU s | RSS |
|---|---|---|---|---|
| **Python today**: kokoro-onnx int8 on onnxruntime 1.29 | 1.05 s | **2.40 s** | 3.1 | 390 MiB |
| Python, int8, onnxruntime 1.30 (throwaway env) | | 2.47 s | 3.2 | |
| Python, int8, onnxruntime 1.31 (throwaway env) | | 0.40 s | 1.0 | |
| Python, full-precision model, onnxruntime 1.29 | | 0.49 s | 1.4 | 634 MiB |
| **Rust: `ort` (ONNX Runtime 1.31), int8** | 0.30 s | **0.32 s** | 0.88 | 341 MiB |
| Rust: `ort`, int8, 2 threads | 0.31 s | 0.47 s | 0.82 | 342 MiB |
| Rust: `ort`, full-precision model | | 0.36 s | 1.17 | 605 MiB |
| Python today, fallback: the `piper` executable, per sentence | (in synth) | 0.72 s | 6.85 | 242 MiB |
| Rust: piper voice through `ort`, kept loaded | 0.75 s | 0.055 s | 0.17 | 195 MiB |

RSS grows with sentence length: 497 MiB after a 9 s sentence in Rust, 544 MiB in Python.

**The int8 model is slow on onnxruntime 1.30 and older, and the installed one is 1.29.**
The 0.46 s in [audio-channels](../../audio-channels.md) is what the full-precision model
measures here (0.49 s), not int8. Rust is fast here because the `ort` crate ships 1.31, not
because it is Rust.
See [Expected gain](#expected-gain).

**Grapheme-to-phoneme.** kokoro-onnx calls `phonemizer`, which loads `libespeak-ng.so`
1.52 and its data from the `espeakng_loader` wheel in the venv (21 MB). There is no system
espeak-ng. In Rust, `espeak-rs` builds espeak-ng from source and links it statically. Its
raw output differs from phonemizer's in three ways, all found and fixed in the spike:

1. espeak-ng drops punctuation. phonemizer cuts the text at punctuation, phonemizes the
   pieces and puts the marks back (`preserve_punctuation=True`). Kokoro needs the commas
   and full stops for its pauses. About 30 lines.
2. A mark between two digits is part of a number: "7,029" must reach espeak-ng whole, or
   it is read "seven, zero twenty nine".
3. British English is the espeak voice `en`, not `en-gb` (phonemizer resolves that through
   the voice list).

With those, the Rust phoneme string is **identical to Python's for all six test cases**
(three sentences, US and British). piper voices use the same espeak-ng phonemes and the id
map in their `.onnx.json`, so the piper fallback works in Rust with no `piper` executable.

Still to port from kokoro-onnx, not spiked: trimming silence from each result (a librosa
`trim` at 60 dB) and splitting text longer than 510 phonemes. The spike's wavs are in
`rust/spikes/out/tts/` if you want to listen; they were written, not played.

A pure-Rust G2P exists (`misaki-rs`, MIT, a port of Kokoro's own dictionary G2P), but
without espeak-ng it turns every out-of-vocabulary word into a placeholder, and
out-of-vocabulary words (Ouratite, Laranite, Checkmate Station) are what this assistant
says. It is not an alternative.

### Licence

espeak-ng is GPL-3.0-or-later. Linking it statically makes the `gamehaild` binary a GPL
work; gamehail's source is MIT. The Python daemon has the same dependency through
`phonemizer` (GPL-3) and `espeakng_loader`. For a tool built and run on your own machine
this changes nothing. It matters only if binaries are ever distributed, and then the
least bad route is a helper: a separate GPL `gamehail-g2p` executable that reads text and
writes phonemes on a pipe, leaving the daemon MIT. G2P takes 0.3 ms per sentence, so a
pipe costs nothing. `synth::Phonemizer` is a trait so either can sit behind it. The
skeleton assumes static linking.

### What the daemon will link

| dependency | what it brings | build cost |
|---|---|---|
| `ct2rs-sys` (features `dnnl`, `openmp-runtime-comp`) | CTranslate2 and oneDNN, built from source with cmake; needs `libgomp` at run time (present) | 3 min 46 s at `-j 6` |
| `ort` 2.0.0-rc.15 | ONNX Runtime 1.31, a prebuilt static library downloaded at build time | seconds |
| `espeak-rs` | espeak-ng, built from source with cmake; its `espeak-ng-data` directory (8.7 MB as built) must be installed beside the executable or named in `PIPER_ESPEAKNG_DATA_DIRECTORY` (the compiled-in default is the build directory) | not timed separately |

Edition 2024 makes `std::env::set_var` unsafe, and the workspace forbids unsafe code, so
the daemon cannot point espeak-ng at its data by setting that variable for itself: install
the data beside the executable, or set the variable in the systemd unit.

## Behaviour parity checklist

Each line is something the Python daemon does that the Rust one must do, with where it
comes from. A ticked line has a Rust test. "Fakes only" means the real program or device was
never tried.

### Config (`config.py`)

- [x] Four layers, later wins: file, `[profiles.<name>]`, `<name>.local.toml`, its profile
      table. Profile: argument, else overlay `profile`, else file `profile`, else `default`.
- [x] A layer replaces keys of a section, not nested values: an overlay `[[tts.channels]]`
      replaces the whole list, and so does `[tts.routes]`.
- [x] An unknown key in a known section is an error naming the section; unknown top-level
      keys are ignored. Missing files are empty layers.
- [x] `~` expanded in `mcp_config`, `add_dirs`, `voice_model`, `fallback_voice`, channel
      `voice_model`, `work_dir`.
- [x] `work_dir` is created and appended to `backend.add_dirs` once.
- [x] Defaults equal the dataclasses.
- [x] The `[lab]` section is read (nothing uses it yet, see `open-page`).

### Game modules (`gamemodules.py`, `tests/test_gamemodules.py`)

- [x] **Merge rules**: a user module of the same id merges onto the bundled one. `[game]`
      key by key; `[mcp]` server by server, so a user `[mcp.scmcp]` keeps a bundled
      `[mcp.other]`; top-level `mcp_config` from the user file; everything else bundled.
- [x] Vocabulary is `vocabulary`, then `vocabulary_static`, then `vocabulary_generated`,
      order kept, duplicates dropped at their later positions.
- [x] `[game]` may be absent (top level read as the game table); id and name default to
      the file stem.
- [x] A module file that does not parse is logged and skipped.
- [x] Detection: case-insensitive substring of `/proc/<pid>/comm`. Resolve: override, then
      detection if `auto_switch`, then default; an unknown override is logged and ignored.
- [x] Inline `[mcp.*]` is written to `<work_dir>/mcp-<id>.json` as `{"mcpServers": ...}`
      with `$VAR` expanded in `command`, `url`, `args`; unset variables stay as written.
- [x] `mcp_config` is `$VAR`- and `~`-expanded and wins over inline tables.

### Control socket (`ipc.py`, `tests/test_ipc.py`, `tests/test_deck_client.py`)

- [x] Every command and reply in `protocol.rs`, byte-compatible with what
      `ghdeck/client.py` reads, including the error texts (`unknown action 'x'`,
      `unknown cmd 'x'`, `empty text`, `bad json: ...`).
- [x] `mute.on` defaults to true and is read by truthiness; `action` defaults to
      `ask_voice`; `ask` uses `channels`, else the `route`, else the `ask_voice` route.
- [x] `ask` replies at once and answers on a worker thread.
- [x] Bad JSON and a failing command get an error reply; neither ends the connection or
      the daemon.
- [x] A stale socket file is removed; a live one is "another gamehail is listening". Mode
      0600. Only the instance that bound the socket removes it.
- [x] `GAMEHAIL_SOCKET` overrides the path.
- [x] **The unmodified deck client (`ghdeck/client.py`) drives `gamehaild`**: status, ask,
      show-last, mute, press, release, cancel. In `tests/daemon.rs` with a fake `claude`, and
      once by hand with the real one.
- [ ] `open-page`: `lab.py` is not ported. The key gets "this daemon cannot open lab pages
      yet".

### Pipeline (`pipeline.py`, `tests/test_show_last.py`)

- [x] Press: remember the time, emit the right `listening` status, cancel speech, start
      recording, then for `ask_screen` take the screenshot **on key-down** but in the
      background, so the microphone does not wait for it; "screenshot captured" is shown only
      if there is a picture and the key is still held (`tests/test_screenshot_key.py`).
- [x] Release under `min_hold_ms`: emit `hide`, drop the screenshot, no question.
- [x] One question at a time: a second release while one is in flight is dropped.
- [x] Empty transcription: `heard nothing`, or the "wrong input device?" form when the
      peak is under 0.01. A transcription error is shown as the answer.
- [x] `answer ""`, then `append` per chunk, then a closing `answer <text>` (or `no answer`)
      so the state returns to idle.
- [x] **Pinned last answer**: the last *finished* exchange is kept as a pair; `show-last`
      pins it (only if the overlay is enabled, else "shown in the tray"), a second press
      hides it with a direct `hide` that does not claim idle, any emit unpins, and the flag
      changes under the same lock as the publish.
- [x] **`move-overlay` ends the pin**, in the daemon: Python does it in the UI's dispatcher
      (`ui/app.py`), which a socket client cannot. The first version missed this, and its
      test in `test_show_last.py` was not ported, while the line above was already ticked.
- [x] Module switch: prompt, tools, model, effort (only when the module sets them), MCP
      config, vocabulary and respellings; the session is reset when a module was already
      active. Process scan at most every 5 s.
- [x] Every reset re-warms in the background; the warm-up question calls a tool and emits
      nothing.
- [x] `status` has every field of `Pipeline.status`.
- [x] Shutdown on SIGTERM or SIGINT, also in the middle of an answer: socket, microphone,
      speech, `claude`; nothing is left running.
- [ ] One failing shutdown step does not strand the rest: written, no test makes a step fail.
- [x] Known differences: a `claude` that cannot be started is shown as `[backend error] ...`
      (Python leaves the key on "thinking"); the socket is up before the models are loaded;
      `ask` waits for its spoken answer (Python cuts it off).

### Backend (`backends/claude_cli.py`, `tests/test_backend_recovery.py`)

- [x] `build_argv` flag for flag, in order (`docs/backend-modes.md` says why each exists).
- [x] Stream parsing: text deltas as they arrive; `result` ends the turn; `is_error`
      becomes `[backend error] ...`; a `result` with no deltas carries the text.
- [x] **Recovery from dead MCP sessions**: a failed `mcp__*` tool result whose text matches
      the dead-connection patterns, or is marked `downstream_unreachable`, on a warm child
      with nothing streamed yet, replaces the child and replays the question **once**.
      Otherwise the child is marked stale and replaced before the next question.
- [x] An ordinary tool error does not match. A server down on a child's first turn is not
      replayed. `init` reporting a failed server counts on warm children only, and only
      for `--mcp-config` servers.
- [x] **Per-reader queue**: each child's stdout is pumped by its own thread into its own
      channel, so a replaced child's late output and end-of-stream never reach the next
      child's turn.
- [x] Timeout: no line for `timeout_s` yields `[backend timeout]` and marks the child
      stale.
- [x] `max_turns` recycling; a child that died between questions is replaced.
- [ ] A broken stdin pipe restarts the child and writes once more: written, but the test's
      dead child is noticed before the write, so this exact path is untested.
- [x] A reset or a shutdown gets through while a question is being answered.
- [x] Known differences in oneshot mode: `timeout_s` applies, questions take turns, and a
      reset does not spend a call on warming a session that does not exist.
- [x] `GAMEHAIL_CLAUDE_BIN` overrides the binary (the tests depend on it).
- [x] Replay `tests/fixtures/mcp_invalid_session.jsonl` through the Rust parser.

### Speech-to-text (`stt.py`, `tests/test_stt_prompt.py`)

- [x] **Prompt token budget**: 220 tokens, the longest *prefix* of the vocabulary, each term
      costing the tokens of `" {term},"`, counted with the model's tokenizer; cached until
      the vocabulary changes.
- [x] Under 250 ms of audio is a mis-tap: empty text, model not run.
- [x] Greedy, no conditioning on previous text, configured language.
- [x] Silence is not transcribed (Silero VAD; see the spike notes).
- [x] Known difference: no GPU, so no "GPU failed mid-question, redo on CPU" path.

### Text-to-speech (`tts.py`, `kokoro.py`, `tests/test_tts_fanout.py`, `tests/test_kokoro.py`)

- [x] Sentences are cut at whitespace after `. ! ? ; :` and at newlines, and spoken as they
      complete; markdown characters and links are stripped.
- [x] **Respelling**: whole words, case-sensitive, longest entry first, from the game
      module's `pronounce` table; the overlay still gets the written form.
- [x] **Peak limiter**: the peak is pulled down to `tts.peak`, never up; 0 or >= 1.0
      disables it.
- [x] One synthesis per distinct voice, then the same PCM to every channel using it.
- [x] **One writer thread per player**, all players started before any is fed, so channels
      play at the same time and the second player's stdin never sits idle.
- [x] `pw-play` arguments exactly, including `application.name`, `media.name`, no media
      role, `--target` only for a non-default sink; `aplay` as the alternative. Fakes only.
- [x] Unknown or disabled channels and channels without a usable voice are skipped.
- [x] Kokoro: CPU only, `kokoro_threads` intra-op threads, one inter-op, spinning off;
      speed is `clamp(1 / length_scale, 0.5, 2.0)`; voices starting with `b` are British.
- [x] Kokoro failure falls back to piper at piper's sample rate (`fallback_voice`, else the
      first installed piper voice); with none, silence and a warning.
- [x] Cancel drops queued sentences and kills players mid-sentence; mute cancels too.
- [x] Warm-up renders "Ready." and plays nothing.
- [x] Known difference: no `piper` executable is needed, so "piper not found" is no longer
      a reason speech is unavailable.

### Capture and screenshots (`capture/audio.py`, `capture/screen.py`)

- [x] Mono float at `stt.samplerate`, truncated to `max_seconds`; a second `start` while
      recording is ignored; `stop` without `start` is empty audio.
- [x] Known difference: `stt.input_device` is a PortAudio name in Python and a PipeWire
      node name in Rust. Empty (your current value) means the default in both.
- [x] `spectacle -b -n -a|-f`, ffmpeg downscale to `max_width` at `-q:v quality`, PNG kept
      if the downscale fails, 10 newest kept. Fakes only.
- [ ] A recording through the real `pw-record`, and sound through the real `pw-play`.

## Work split

Two workers, no shared files. Each adds dependencies to its own crate's `Cargo.toml` with
`name.workspace = true`; the versions are already in the root manifest. `Cargo.lock` is
the one file both will change: regenerate it on conflict, do not hand-merge.

**Worker A, control plane.** Owns `rust/crates/gamehail-control/**` and
`rust/crates/gamehaild/src/backend.rs`.

1. `paths.rs`, `config.rs` with layering tests against synthetic files and against a copy
   of the shape of the real config (never the real directory).
2. `games.rs`; port every test in `tests/test_gamemodules.py`.
3. `protocol.rs`, `events.rs`, `server.rs`, `client.rs`; port `tests/test_ipc.py`; then
   run the unmodified `ghdeck/client.py` against the Rust server on a temp socket.
4. `backend.rs`; port `tests/test_backend_recovery.py` with a fake `claude` script through
   `GAMEHAIL_CLAUDE_BIN`, and replay the recorded fixture.

**Worker B, audio.** Owns `rust/crates/gamehail-audio/**` and
`rust/crates/gamehaild/src/screen.rs`.

1. `text.rs`, `playback.rs`, `voices.rs`; port `tests/test_tts_fanout.py` with stub player
   commands and the respelling tests from `tests/test_kokoro.py`.
2. `synth.rs`: G2P from `spikes/tts-kokoro` (keep the six-case phoneme comparison as a
   test), Kokoro, piper, the fallback; then silence trimming and long-text splitting.
3. `speaker.rs`: the queue, cancel, mute, warm-up.
4. `stt.rs` from `spikes/stt-ct2`: mel, prompt, budget (port `tests/test_stt_prompt.py`),
   then Silero VAD. Transcribe the wavs in `spikes/wav/` as an `#[ignore]` test.
5. `capture.rs` with a fake recorder command; `screen.rs`.

**Then, one person** (whoever finishes first): `gamehaild/src/pipeline.rs` and `main.rs`,
porting `tests/test_show_last.py` and the pipeline half of `tests/test_gamemodules.py`
with fake backend, recorder, transcriber and player. Last, an end-to-end run on a private
socket and temp config with a fake `claude`, wav input and stub players.

Rules for all three: the user's daemon and `~/.config/gamehail` are never touched; a test
daemon uses its own socket and config directory; no test plays audio or records; heavy
builds run as `nice -n 19 cargo ... -j 6`.

## Phase 1 result

Measured 2026-12-23 with the game running (load average 24 to 26), on a private socket with
a copy of the live config, fake `pw-play` and `pw-record`, the real `claude` and the real
`starorg-codex`. Accuracy with a real voice, a real microphone and real speakers is untested.

| | `gamehaild` | Python daemon (live, with its UI) |
|---|---|---|
| idle CPU, two 10 s samples | 0.0%, 0.0% of a core | 0.6%, 0.5% |
| memory after warm-up, no question yet | 513 MiB | not measured |
| memory after questions (RSS + swap) | 921 MiB after two; levels off at 1,066 MiB | 558 MiB; peak RSS 874 MiB |
| the same with the malloc settings in `gamehaild.service` | 875 MiB after three | |
| VRAM | 0 | 836 MiB |
| SIGTERM to exit | 0.29 s | not measured |

**Memory did not go down.** The estimate below (1.3 GB to 0.9 or 1.0 GB) had the Rust side
right and the Python side wrong.

| question | how | time | answer |
|---|---|---|---|
| Where do I mine quantanium? | `gamehaild`, deck client, warm session | 3.1 s | Quantainium spawns on the surface of Stanton moons and planets, such as Daymar, Cellin, Yela and Hurston, and it also turns up in asteroid fields. |
| | `gamehaild ask --no-tts`, new session | 2.9 s | Quantainium spawns in the Stanton planetary surface deposits, including Hurston, Arial, Aberdeen, Magda and Calliope. |
| | `gamehail ask --no-tts`, new session | 3.2 s | Quantainium spawns in asteroid belts and on the surfaces of Hurston's moons and others, with Calliope, Arial, Aberdeen and Magda confirmed. Want the full list? |
| Where can I buy an FS-9 LMG? | `gamehaild`, spoken (synthetic voice), warm session | 2.1 s, 2.8 s from key release | Guns Orbituary at Bloom in Pyro sells the FS-9 LMG for 7,029 aUEC, and Ruin Station does too at the same price. Want the Stanton options? |
| | `gamehail ask --no-tts`, new session | 3.4 s | FS-9 LMG is 7,029 aUEC at Guns Orbituary on Bloom in Pyro, and Guns Ruin at Ruin Station sells it for the same price. |

One run each: the differences in time and wording are within what `claude` varies by itself.
The `claude` command line of the two daemons is identical except for the paths of the copied
config.

## Phase 2

- The Python overlay, tray and settings window attach to `gamehaild` as a `subscribe`
  client instead of holding the pipeline in-process. They need commands that do not exist
  yet: reload config (the settings window pushes changes into the live pipeline today),
  pick the input device, quit, and "transcribe this test recording".
- The tray's and the settings window's "Move overlay" must send `move-overlay` to the
  daemon, not queue the event locally as they do today, or the daemon keeps the pin.
- evdev hotkeys (`hotkeys.py`).
- Voice and model downloads (`voices.py`, `kokoro.download`), or leave them in Python.
- The switch itself. The unit is `rust/gamehaild.service`, not installed.
- `lab.py` (the deck's Open Lab Page key), or leave it to the Python UI.
- Whisper on Vulkan as an option, if the 0.4 s matters.
- An int8-converted CTranslate2 model, which should roughly halve the model's memory
  (not measured).
- The G2P helper process, only if binaries are to be distributed.

## Expected gain

The Python daemon idles at about 0.3% CPU and about 1.3 GB RSS, with 836 MiB of VRAM for
Whisper. Answer time is dominated by the `claude` call: 2.9 s for a first turn and 1.07 s
for a follow-up before any tool call ([backend-modes](../../backend-modes.md)).

What a Rust daemon **will** change, from the numbers above:

- **VRAM: 836 MiB to 0**, because speech-to-text moves to the CPU.
- **Memory: roughly 1.3 GB to 0.9 or 1.0 GB.** (Since measured: this did not happen, see
  [Phase 1 result](#phase-1-result).) This is a sum of the two measured engines
  (558 MiB Whisper, 341 to 497 MiB Kokoro) plus a small daemon, not a measurement of a
  running `gamehaild`; there is none yet. Until the UI is ported, the Python UI process
  runs beside it and takes some of that back (not measured).
- **First spoken sentence: about 2 s sooner** on your current settings (2.40 s to 0.32 s
  to synthesise a 4.6 s sentence, both measured at low priority beside the game), and 3.1
  CPU seconds down to 0.9.
- **piper voices, when used: 0.72 s and 6.85 CPU seconds per sentence down to 0.055 s and
  0.17**, because the model stays loaded instead of a process starting per sentence.
- **Install size**: the venv's CUDA libraries alone are 2.2 GB; the daemon becomes one
  binary of roughly 80 to 90 MB (the two spike binaries are 49 and 31 MB) plus 8.7 MB of espeak-ng data.
- **Fewer failure modes**: no hand-preloaded CUDA libraries, no GPU-fails-mid-question
  path, no `os._exit` to get past native threads at shutdown.

What it **will not** change:

- **Answer time.** `claude` and the MCP calls are the wait. Rust does not touch them.
- **Speech-to-text gets 0.37 s slower**, not faster, per question (CPU against CUDA).
- **Idle CPU.** 0.3% of one core is already nothing; removing two polling loops is not a
  reason to port.
- Answer quality, the deck plugin, the overlay.

And the part that argues against the port: **the two largest wins do not need Rust.**

- Kokoro int8 is slow because of onnxruntime 1.29. On 1.31 the same Python code takes
  0.40 s instead of 2.40 s. Raising the dependency, or setting `kokoro_model = "full"`
  (0.49 s, at 634 MiB), gets the speech win today.
- `[stt] device = "cpu"` in the Python daemon measured 0.44 s per command with no VRAM.
  That is the same trade as the Rust decision above, available now.

What is left that only the port gives: the install size, piper in-process, and a daemon without the CUDA userland. That is a robustness and
footprint case, not a speed case. It also costs a C++ build of about five minutes and two
large native dependencies to keep building.
