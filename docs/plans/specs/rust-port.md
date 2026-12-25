---
title: Rust port
tags: [plans, spec, rust]
updated: 2026-12-25
status: active
---

# Rust port

A headless daemon, `gamehaild`, that can replace the Python daemon's engine without
anything else changing: same config files, same game module TOMLs, same control socket,
so the Stream Deck plugin works against it unmodified. It has been the default engine
since 2026-12-24; the Python engine stays as the fallback (`scripts/use-engine.sh python`)
and as the reference the parity tests run against.

Code is in `rust/`. Phase 1 (the engine) and phase 2 (the Python UI attached to it) are
written and run end to end on a private socket. What was checked, what it gains and what is
missing before a switch is in [Phase 2 result](#phase-2-result). `rust/spikes/` holds the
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
hotkeys, voice downloads, writing config. See [Phase 2](#phase-2) and the
[Phase 2 contract](#phase-2-contract).

**Never touched by phase 1:** `src/gamehail/` and the deck plugin. (Phase 2 changes the UI,
`cli.py` and `overlay.py`; the Python engine and the deck plugin are still untouched.) The Python tests stay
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
      lab.rs              Open Lab Page                      <- lab.py
      hotkeys.rs          /dev/input keys while no UI is up  <- hotkeys.py
      mcp.rs              hosted MCP servers over HTTP       <- prewarm.session, reachable
      bridge.rs           ends claude's session on one       (new)
      prewarm.rs          background reads of slow data      <- prewarm.py
      names.rs            names taught by the MCP server     <- names.py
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
- [x] `~` expanded in `mcp_config`, `mcp_fallback`, `add_dirs`, `voice_model`, `fallback_voice`, channel
      `voice_model`, `work_dir`.
- [x] `work_dir` is created and appended to `backend.add_dirs` once.
- [x] Defaults equal the dataclasses.
- [x] The `[lab]` section is read and used by `open-page`.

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
- [x] `mcp_config` is `$VAR`- and `~`-expanded and wins over inline tables. `mcp_fallback` is
      expanded in the same way; a relative path in either stays relative.
- [x] `prewarm`, `names_tool` and `mcp_fallback` are read as in Python (`parity.rs`).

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
- [x] `open-page`: `lab.py` is ported. `tests/lab.rs` runs the same answers through both and
      compares; tried once with the real `claude`, the real codex and a fake browser.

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
      pins it (only while an overlay is attached, else "shown in the tray" or "no overlay
      running"; Python goes by `overlay.enabled`), a second press
      hides it with a direct `hide` that does not claim idle, any emit unpins, and the flag
      changes under the same lock as the publish.
- [x] **`move-overlay` ends the pin**, in the daemon: Python does it in the UI's dispatcher
      (`ui/app.py`), which a socket client cannot. The first version missed this, and its
      test in `test_show_last.py` was not ported, while the line above was already ticked.
- [x] Module switch: prompt, tools, model, effort (only when the module sets them), MCP
      config and fallback, vocabulary and respellings; the session is reset when a module was already
      active. Process scan at most every 5 s.
- [x] The log says which lookups each answer came from (`from: item {"key": "K2 rifle"}`),
      character for character as Python writes it (`gamehaild/tests/parity.rs`).
- [x] A typed or preset question puts `» <question>` on the overlay first.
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
- [x] **Hosted sessions end with their child.** `claude` opens a session on a hosted server and
      never sends the `DELETE` that ends it, however it is stopped (2.1.346: end of input,
      SIGINT, SIGTERM), so every child replaced left a process on the gateway. The child now
      gets a private copy of the MCP config in which `gamehaild mcp-bridge` stands in for each
      `http` server: a small process (8 to 17 MiB) that passes messages on and ends the session
      when its input ends or it is signalled, also when the daemon is killed. Seen with the real
      `claude` against a recording server and, once, the gateway. Differences to the direct
      connection: `claude` does not reconnect a failed server by itself, the recovery rules
      here do that; entries with `${VAR}`, `headersHelper`, `oauth` or type `sse` are left as
      they are, and a server that needs a login made in `claude` does not work. **The Python
      daemon still leaves its sessions open.**
- [x] An ordinary tool error does not match. A server down on a child's first turn is not
      replayed. `init` reporting a failed server counts on warm children only, and only
      for `--mcp-config` servers.
- [x] **Per-reader queue**: each child's stdout is pumped by its own thread into its own
      channel, so a replaced child's late output and end-of-stream never reach the next
      child's turn.
- [x] **Fallback server** (`mcp_fallback`): a failed connection is checked with an MCP
      handshake; a hiccup stays on the hosted server, one that is down is swapped for the
      fallback and back, tried again at most once a minute; also at a new child's first
      question; at most one replay. Which servers count as reachable is compared with Python
      against one HTTP server.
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

### Hotkeys (`hotkeys.py`)

- [x] Off by default, read-only, never grabbed. The UI process runs them while it is
      attached, `gamehaild` itself while none is. Tested on named pipes only.
- [ ] A real key or joystick button on `/dev/input`.
- [ ] Known gap: if a UI attaches while a key is held, both report the release, and the
      overlay may hide for a moment before the answer.

### Background reads and names (`prewarm.py`, `names.py`)

`feat/codex-voice-ui-rust` is merged up to 9b8ac95 and the engine is level with it.

- [x] Each server started by command, in `mcp_config` and `mcp_fallback`, gets the `prewarm`
      calls `allowed_tools` lets the assistant make to it; at startup, and 30 s after one of the
      module's processes newly appears. With `--no-warmup` too, as in Python.
- [x] Names are asked of a hosted server over streamable HTTP first, then of a local one, of
      `mcp_config` only. Every session gamehaild opens for this is ended with `DELETE`. `gamehaild/tests/parity.rs` runs
      both engines against the same servers and compares every request.
- [x] `~/.cache/gamehail/names-<id>.json` is one file for both engines, byte for byte the same
      for the same answer, so switching does not restart a session. The filter and what is
      added to prompt, vocabulary and `pronounce` are compared with Python on a real
      `voice_guide` answer (`tests/fixtures/voice_guide.json`, other lists cut short).
- [x] New names wait up to 120 s for the answer in progress, a typed one included (Python waits
      for spoken ones only).
- [x] Known differences: one malformed entry in the server's list costs that entry, where Python
      can drop the whole list; a session whose handshake was refused is ended too; a shutdown
      waits at most 6 s for a silent server, as Python does.
- [ ] A game start on the real machine: the process trigger is tested with made-up process
      lists only.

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

The goal: `gamehaild` is the engine and the existing PyQt6 UI runs beside it as a separate,
light process attached over the socket, with nothing lost; the Python all-in-one daemon
keeps working unchanged as the fallback; switching either way is one command. The wire
format and who builds what is the [Phase 2 contract](#phase-2-contract).

- The overlay, tray and settings window take an `EngineClient` instead of the pipeline
  object, and `gamehail ui` runs them on a `subscribe` connection.
- The engine gains what the UI did in-process: reload config, stop speaking, quit, list
  microphones, the microphone test, voice samples, and the key and level events.
- The tray's and the settings window's "Move overlay" send `move-overlay` to the engine
  instead of queueing the event locally, or the engine keeps the pin.
- evdev hotkeys: the UI process runs `hotkeys.py` and sends `press` and `release` like a deck
  key. While no UI is attached, `gamehaild` reads the same keys itself.
- Voice and model downloads stay in Python (`voices.py`, `kokoro.download`); the UI tells
  the engine to `reload` afterwards.
- `lab.py` is ported to Rust, so the deck's Open Lab Page key works without any UI.
- The switch: `rust/gamehaild.service` plus a new `scripts/gamehail-ui.service`.

Not phase 2, unchanged from before:

- Whisper on Vulkan as an option, if the 0.4 s matters.
- An int8-converted CTranslate2 model, which should roughly halve the model's memory
  (not measured).
- The G2P helper process, only if binaries are to be distributed.

## Phase 2 contract

Two workers build against this section at the same time: one the Rust engine, one the
Python UI. It is the only thing they share. The types are in
`rust/crates/gamehail-control/src/protocol.rs` (with the `Engine` trait in `server.rs`)
and in `src/gamehail/engine_client.py`; both exist, compile and are tested for the exact
lines below. A change to a line here is a change to all three, agreed first.

### Rules that do not change

- One JSON object per line in, one per line out. Every command gets exactly one reply
  line; `subscribe` gets one reply line and then events.
- Every phase 1 command and reply is as it was. The deck plugin is not modified.
- New things are additive: new commands, new optional fields on old commands, new keys at
  the end of `status`, new event kinds that a subscriber must ask for.
- Sent to the Python daemon, every new command is answered
  `{"ok": false, "error": "unknown cmd '<name>'"}` and nothing happens. `cancel` with
  `speech_only` is an ordinary `cancel` there. Tested: `parity.rs`,
  `the_python_daemon_shrugs_at_the_phase_2_commands`.
- An engine that knows a command by name and cannot do it yet answers
  `{"ok": false, "error": "not supported yet"}`. That is what every new command answers
  today: the `Engine` trait's defaults.

### Where each thing the UI did in-process goes

| what the UI does today | file | becomes |
|---|---|---|
| drains the pipeline's event queue | `ui/app.py` `Dispatcher` | `subscribe` stream, same `(kind, payload)` pairs |
| clears the pin when it sees `move_overlay` | `ui/app.py` | the engine does it (phase 1 already); `EngineClient.overlay_moved` for the in-process case |
| `key_held`: `bool(pipeline._press_at)`, polled | `ui/app.py`, `overlay.py` | event `key`, and `key_held` in `status` |
| `mic_level`: `pipeline.recorder.level`, polled every 45 ms while listening | `ui/app.py`, `overlay.py` | event `level`, on the same connection, only while a key is held |
| SIGTERM, tray "Quit gamehail" put `quit` on the queue | `ui/app.py`, `ui/tray.py` | SIGTERM ends this UI only; the tray sends command `quit` |
| route lines, mute tick, "Hide last answer" in the tray menu, read from the shared config and `pipeline.pinned` | `ui/tray.py` | fields of `status`, asked for as the menu opens and after a `changed` event |
| `Overlay.dismissed` (a right-click) sets `pipeline.pinned` | `ui/app.py` `Dispatcher` | command `unpin`, through `EngineClient.overlay_dismissed` |
| Show last answer | `ui/tray.py` | command `show-last` (exists) |
| Stop speaking: `speaker.cancel()`, overlay stays | `ui/tray.py` | command `cancel` with `speech_only` |
| Mute speech | `ui/tray.py` | command `mute` (exists); other UIs hear `changed` `muted` |
| New context | `ui/tray.py` | command `reset` (exists) |
| Move overlay: queues `move_overlay` locally | `ui/tray.py`, `ui/settings.py` | command `move-overlay` (exists); the event comes back |
| Save: writes `config.local.toml`, then pokes the values into the live pipeline (`_apply_live`) | `ui/settings.py` | the UI writes the file itself (`config.save_patch`), then command `reload` |
| `overlay_config` after Save | `ui/settings.py`, `overlay.py` | stays inside the UI process; another UI learns from `changed` `config` and reads the files |
| "Restart gamehail to change: ..." | `ui/settings.py` | `restart` in the `reload` reply, plus what the UI knows of itself (showing the overlay) |
| microphone list (`sounddevice`) | `ui/settings.py` | command `devices`: the ids are the engine's own |
| microphone test: records 3 s, transcribes with the pipeline's model | `ui/settings.py` | command `mic-test` |
| channel test and voice preview: a `Speaker` in the UI sharing the daemon's Kokoro | `ui/settings.py`, `ui/voicepicker.py` | command `say`; in-process it stays as it is |
| output list, default sink (`pactl`) | `ui/settings.py`, `ui/voicepicker.py` | the UI by itself, as now |
| game list, "running" mark, module's model and effort note | `ui/settings.py` | the UI by itself from the module files and `/proc`; the active game and model are in `status` |
| the user's own model, effort, mode (`_configured_backend`) | `ui/settings.py` | the UI by itself from the config files |
| voice list, voice and Kokoro downloads | `ui/settings.py`, `voices.py`, `kokoro.py` | the UI by itself; `reload` afterwards |
| `overlay.enabled` deciding whether an answer can be pinned | `pipeline.py` | what the subscriber says it is: `"ui": "overlay"` |
| evdev hotkeys | `hotkeys.py` | the UI process runs the listener and sends `press`/`release`; with no UI attached the engine reads the keys |
| `refresh_module(force=True)` after Save | `ui/settings.py` | part of `reload` |
| `pipeline.speaker._kokoro`, `pipeline.transcriber` handed to the window | `ui/settings.py` | not needed: the engine speaks and transcribes |

### Commands

Unchanged, for completeness: `press`, `release`, `ask`, `cancel`, `reset`, `mute`,
`move-overlay`, `show-last`, `open-page`, `status`.

**`subscribe`**, with two optional fields:

```
-> {"cmd": "subscribe", "ui": "overlay", "events": ["key", "level", "changed"]}
<- {"ok": true, "subscribed": true, "events": ["key", "level", "changed"], "state": "idle", ...status}
<- {"kind": "key", "payload": "down"}
...
```

- `ui`: `"overlay"` if this client has an overlay window, `"tray"` if it only has a tray
  icon; absent, `""` or `null` for an observer. Anything else:
  `{"ok": false, "error": "unknown ui 'hud'"}`.
- `events`: the extra kinds wanted, of `key`, `level`, `changed`. Other names are dropped
  without an error; the greeting's `events` lists what this stream will carry, so a newer
  UI can tell what an older engine does not send.
- A bare `{"cmd": "subscribe"}` is the phase 1 stream exactly, with `"events": []` added
  to its greeting.
- A client that names a `ui` keeps its sending side open: the engine reads end-of-file on
  it as that UI having gone (within half a second), and stops counting its surface.

**`cancel`** with a field: stop speaking, leave the overlay and the state alone.

```
-> {"cmd": "cancel", "speech_only": true}
<- {"ok": true}
```

**`unpin`**: the overlay was right-clicked away, so a pinned answer is no longer up.

```
-> {"cmd": "unpin"}
<- {"ok": true}
   if an answer was pinned, subscribers get {"kind": "hide", "payload": ""}
```

Not `show-last`, which is a toggle: it would put the answer back up if a question or another UI
had ended the pin meanwhile. An engine without the command says `unknown cmd 'unpin'`, and the
only loss is that the next `show-last` hides what is already gone.

**`reload`**: read the config files again and apply what can change live.

```
-> {"cmd": "reload"}
<- {"ok": true, "restart": ["backend.mode"]}
<- {"ok": false, "error": "config: unknown key 'colour' in [overlay]"}
```

The engine reads the same file and profile it started with, and puts its command-line
overrides back on top. Applied live: `tts` channels, routes, default and per-channel
voices, `length_scale`, `peak` and `enabled` (the file wins over an earlier `mute`);
`stt.input_device`; `screen.enabled`; `games.override`, switching module and session if it
now resolves to another game; `backend.model` and `effort` for the next session, with the
game module's own on top as at startup. Voices are looked up on disk again. `restart` lists
every key (`section.key`) whose saved value differs from what the engine runs with and
that it did not apply. A file that does not load is the error, and the engine keeps what it
has. On success it publishes `changed` `config`. `[hotkeys]` is applied too; `[overlay]` and `[ui]` are the UI's and the
engine ignores them.

**`quit`**: all of gamehail goes.

```
-> {"cmd": "quit"}
<- {"ok": true}
   subscribers get {"kind": "quit", "payload": "user"}, then the engine shuts down as on SIGTERM, exit 0
```

**`devices`**: the microphones the engine can record from.

```
-> {"cmd": "devices"}
<- {"ok": true, "inputs": [{"id": "alsa_input.usb-Blue_Yeti-00.analog-stereo", "name": "Blue Yeti"}]}
```

`id` is the value for `stt.input_device`. It is a PipeWire node name in `gamehaild` and a
PortAudio name in the Python daemon, so a UI asks the engine it is attached to and never
enumerates by itself. A value saved under one engine shows as "(not connected)" under the
other; the empty value, the system default, means the same in both.

**`mic-test`**: record and transcribe. One reply, when it is done.

```
-> {"cmd": "mic-test", "device": "", "seconds": 3.0}
<- {"ok": true, "peak": 0.42, "seconds": 3.0, "text": "testing one two", "failed": ""}
<- {"ok": true, "peak": 0.0, "seconds": 0.0, "text": "", "failed": ""}            no audio arrived
<- {"ok": true, "peak": 0.42, "seconds": 3.0, "text": "", "failed": "model not loaded"}
<- {"ok": false, "error": "could not open this microphone: ..."}
<- {"ok": false, "error": "a microphone test is already running"}
```

`device` defaults to `""` and need not be the configured one (the window tests what is on
screen before saving). `seconds` defaults to 3 and is clamped to 0.5 to 10. The engine uses
a recorder of its own, so a push-to-talk key pressed meanwhile works as usual, and the
loaded model. Nothing goes to the overlay. The client waits `seconds` + 60 s.

**`say`**: speak a sample on one output. One reply, when the sample has ended.

```
-> {"cmd": "say", "sentences": ["This is Heart.", "Shields are holding."],
    "target": "default", "app_name": "gamehail-preview", "volume": 1.0,
    "voice": "/home/u/.local/share/gamehail/voices/af_heart.kokoro",
    "length_scale": 1.0, "peak": 0.5}
<- {"ok": true, "played": true, "stopped": false}
<- {"ok": false, "error": "no voice is installed"}
-> {"cmd": "say", "stop": true}
<- {"ok": true}
```

Only `sentences` is required (empty: `{"ok": false, "error": "empty text"}`). Defaults:
`target` `"default"`, `app_name` `"gamehail-preview"`, `volume` 1.0, `voice` `""` meaning
the configured default voice, `length_scale` and `peak` as configured. A sample is not an
answer: nothing on the overlay, mute does not silence it, it does not wait for or cancel an
answer being spoken, and it is never spoken in a fallback voice (that would be a lie about
the voice). A newer `say` or `say` `stop` ends it and its reply says `"stopped": true`.
`played` false without `stopped` is "this voice made no sound". Which output is the
user's alone (`own_output`) stays the UI's decision; the engine plays where it is told.

**`prompt`**: the prompt as it is used, or would be with a draft of the Advanced tab.

```
-> {"cmd": "prompt"}
-> {"cmd": "prompt", "game": "star-citizen", "advanced": {"instructions": "I fly a Prospector."}}
<- {"ok": true, "game": "star-citizen", "name": "Star Citizen",
    "parts": [{"from": "built-in", "text": "Live Star Citizen assistant. ..."},
              {"from": "server", "text": "\nOres of this build not listed above: ..."},
              {"from": "player", "text": "\n\nThe player added the following ..."},
              {"from": "notes", "text": "\n\nThe player keeps notes of their own ..."}],
    "notes": 12, "heard_by_others": ["squad"],
    "warnings": ["instructions: only the first 4000 of 5120 characters are used"]}
<- {"ok": false, "error": "unknown game 'pong'"}
```

- `game`: a module's id, default the active one. `advanced`: an object with any keys of
  `[advanced.<game>]` ([below](#the-advanced-settings)). A key it has wins, whole, over the
  saved one; a key it lacks is as saved, and `{}` is what is in use.
- The `text`s joined without anything in between are the prompt, to the letter. A part with
  nothing in it is left out. `built-in` is the module's own (read-only in the window),
  `server` what the game's server taught, `player` instructions and misheard words, `notes`
  what is said of the folder.
- `notes`: how many files the assistant can open. `heard_by_others`: the channels where, with
  `knowledge_for_squad` off, no answer comes from the notes.
- `warnings`: what was cut or left out, each `<setting>: <why>`, for showing beside the field.
- Takes some milliseconds; at most two seconds more for a folder that does not answer.

**`try`**: answer one typed question with a draft. One reply, when it is answered.

```
-> {"cmd": "try", "question": "What does a Halsey carry?", "game": "star-citizen",
    "advanced": {"mishears": {"Halsey": "Hull C"}}}
<- {"ok": true, "question": "What does a Hull C carry?", "answer": "A Hull C carries 4,608 SCU.",
    "lookups": [{"tool": "cargo", "args": {"ship": "Hull C"}}], "files": ["routes.md"],
    "seconds": 5.4, "warnings": []}
<- {"ok": false, "error": "empty text"}
<- {"ok": false, "error": "a question is already being tried"}
<- {"ok": false, "error": "no answer within 60 seconds"}
<- {"ok": false, "error": "claude: <what it said>"}
<- {"ok": false, "error": "cancelled"}                  after the next line, or if the client left
-> {"cmd": "try", "stop": true}
<- {"ok": true}
```

`game` and `advanced` are as in `prompt`. The answer comes from a `claude` session of its own that
ends with it: no speech, no event, nothing in `status`, the last answer, the pin or the
conversation. `question` is what was asked, with the misheard words put right as in a spoken one.
`lookups` are those that worked, `files` the notes that were opened. The notes are in play whatever
`knowledge_for_squad` says: only the player reads this. The client waits 75 s and keeps its sending
side open, since end-of-file on it means it has left. `stop` with nothing being tried does nothing.

**`reload`** gains `"warnings"`, as above and for the active game, only when there are any:

```
<- {"ok": true, "restart": [], "warnings": ["knowledge_dir: the folder is not there"]}
```

### The advanced settings

Per game id, written by the UI with `config.save_patch` to `config.local.toml`, or by hand:

```toml
[advanced.star-citizen]
instructions = "I fly a Prospector."
mishears = { "Halsey" = "Hull C" }        # heard -> meant
pronounce = { "Hull C" = "Hull See" }     # written -> spoken
knowledge_dir = "~/notes/star-citizen"
knowledge_for_squad = false
```

```python
config.save_patch({"advanced": {"star-citizen": {"mishears": {"Halsey": "Hull C"}}}}, cfg.path)
engine.reload()
```

- `cfg.advanced.get(game, {})` is the table **as written**, with nothing cut: that is what the
  window edits. What is made of it is `advanced.Advanced.parse(table)`; the limits are
  `MAX_INSTRUCTIONS`, `MAX_MISHEARS`, `MAX_PRONOUNCE` and `MAX_WORDS` in that module, which is
  light enough for the attached UI.
- `save_patch` replaces `mishears` and `pronounce` whole, so a patch has the full table and a
  deleted row stays deleted. Keys that are not in the patch stay.
- Reset is saving empty values (`""`, `{}`, `false`), which also hides what a hand-written
  `config.toml` says.
- A wrong type or an unknown key is a warning, never an error.
- In Python: `EngineClient.prompt(game, advanced)` gives a `PromptView`,
  `try_question(question, game, advanced)` a `Tried` or an `EngineError`, and `stop_trying()`.
  All three work in-process, over the socket and in the settings window by itself. The first
  two block: call them off the Qt thread. `tests/fake_engine.py` answers them
  (`try_answers.clear()` makes a question take its time).

### `status`, and the greeting

Five keys after the phase 1 ones. The Python daemon sends none of them.

```
{"ok": true, "state": "idle", "game": "star-citizen", "game_name": "Star Citizen",
 "busy": false, "recording": false, "muted": false, "profile": "default",
 "backend": "persistent", "model": "sonnet", "question": "", "answer": "",
 "pinned": false, "channels": ["me"], "routes": {"ask_voice": ["me"]},
 "key_held": false, "engine": "gamehaild", "protocol": 2,
 "config": "/home/u/.config/gamehail/config.toml",
 "warmup": {"stt": "ready", "tts": "loading"}}
```

- `key_held`: a push-to-talk key is down now. Not `recording`, which lags behind the
  `listening` event while the microphone opens. (Done in `pipeline.rs`.)
- `engine`, `protocol`: `"gamehaild"`, 2. Absent means the Python daemon, read as 1.
- `config`: the file the engine runs on. A UI loads that file and `profile`, so both
  halves read the same layers whatever `-c` either was started with.
- `warmup`: how loading speech-to-text and speech went at the start: `loading`, `ready` or
  `failed: <why>`; `""` with `--no-warmup`. The socket answers before they are loaded, so
  `state` `idle` alone does not mean that the engine can hear.
- `pinned` is true only while an overlay subscriber is connected to hold the answer up.

### Events

The seven phase 1 kinds are unchanged and go to every subscriber. `quit` gains a meaning
for its payload: `"user"` after the `quit` command, when a UI exits too. `""`, or the
stream simply ending (SIGTERM, a crash, a restart), means the engine is away and may come
back: a UI stays and reconnects.

Three extra kinds, only on a stream that asked for them:

```
{"kind": "key", "payload": "down"}        a push-to-talk key went down and none was held; before "listening"
{"kind": "key", "payload": "up"}          the last held key went up; before whatever the release leads to
{"kind": "level", "payload": "0.137"}     microphone level 0 to 1, every 45 ms while a key is held
{"kind": "level", "payload": ""}          a key is held and the microphone has delivered nothing yet
{"kind": "changed", "payload": "config"}  a reload was applied
{"kind": "changed", "payload": "muted"}   mute went on or off
{"kind": "changed", "payload": "game"}    the game module switched
```

- `key` `up` is the event the overlay lacked: a question dropped because one is already
  being answered produces nothing else, which is why the overlay polls `key_held` today.
- `level` costs nothing while nobody is listening, in either sense. No key held: no
  thread, no line, no wake-up; the engine starts the 45 ms ticker on key-down and stops it
  on key-up. No subscriber asked for `level` (`EventBus::wanted`): the ticker is not
  started. It rides the one `subscribe` connection, about 40 bytes a line.
- `level` is lossy: a subscriber already 8 events behind is skipped (`LEVEL_BACKLOG`), so a
  stalled UI loses meter frames and levels never push it towards the 4096-event cut-off.
- `changed` says "ask `status` again"; the payload says why. Unknown payloads mean the same.

### Who does what in the awkward cases

| case | engine | UI |
|---|---|---|
| UI starts before the engine | nothing | connect fails; retry after 0.25, 0.5, 1, 2, then every 5 s; tray says the engine is not running; commands raise `EngineOffline`; the settings window still edits and saves the files |
| engine restarts while the UI runs | sends `quit` `""` or just closes | on end-of-file: `hide` if a question was on screen (so not stuck on "Listening"), key up, level none, `engine` `offline`; reconnect with the backoff above |
| reconnected | greeting carries `state`, `key_held`, `pinned` | adopt it: `engine` `online`, `changed` `config`; replay `status` if a question is in progress; a `listening` with `key_held` false is hidden, not replayed (`SocketEngine._on_greeting`) |
| overlay dragged, then engine restarts | nothing | the position lives in the UI process and survives |
| two UIs | both get every event; `show-last` pins if either has an overlay | each renders; one saves and sends `reload`, the other gets `changed` `config` and reads the files |
| the settings change during an answer | the answer is finished; if the conversation was told something that no longer holds, the next question starts a new one | |
| channels are moved during an answer that may come from the notes, so that others would hear the rest | it stops being spoken; the overlay still shows it | |
| UI absent | deck keys, `ask`, speech all work; `show-last` replies `{"ok": true, "pinned": false, "has_answer": true, "state": "no overlay running"}` and pins nothing; `move-overlay` replies `{"ok": true}` and shows nothing | |
| only a tray attached | `show-last` replies `"state": "shown in the tray"`, pins nothing | shows the `show_last` payload as a notification, as now |
| the overlay UI leaves while an answer is pinned | the pin ends: `status.pinned` false, the next `show-last` shows again | |
| a slow UI | never waits for it: 5 s write timeout, cut off at 4096 queued events, levels skipped first | reconnects and resyncs from the greeting like any restart |
| the engine is the Python daemon | answers `{"ok": false, "error": "unknown cmd 'subscribe'"}` | `SocketEngine._on_refused`: says the Python daemon has its own UI and exits 0, no retry |
| the UI is the Python daemon's own | | `LocalEngine`: same interface, in-process, behaviour as today |
| settings window alone (`gamehail settings`) | | attaches if an engine answers, else works on the files as today |

### What the engine must do (Rust worker)

Already done in `gamehail-control`: every type and line above, the `Engine` trait methods
with "not supported yet" defaults, the dispatch in `server.rs`, `EventBus` with
`subscribe_with`, `wanted`, `surface`, lossy levels and unsubscribe on drop, a UI's hang-up
noticed without an event, `client::subscribe_with`. And in `pipeline.rs`: the four new
`status` fields.

To build, all in `rust/`:

- [x] `stop_speaking`, `quit` (also wire the shutdown in `main.rs`), `devices` (with
      readable names from `pw-dump`), `mic_test`, `say` and `stop_sample`.
- [x] `reload` as specified, keeping the command-line overrides `main.rs` applied.
- [x] `key` events in `trigger`, in the order given; the `level` ticker.
- [x] `changed`: `muted` from `set_muted`, `game` from `apply_module`, `config` from
      `reload`.
- [x] `show-last` by `bus.surface()` instead of `overlay.enabled`: overlay pins, tray is
      "shown in the tray", none is "no overlay running". A pin without an overlay
      subscriber counts as not pinned, in `status` and in the next toggle.
- [x] `open-page`: port `lab.py` (the tool calls of the last question come from
      `backend.rs`).
- [x] `gamehaild ctl` for the new commands; `gamehaild events --ui/--events` for testing.
- [x] `rust/gamehaild.service`: `Wants=gamehail-ui.service`.
- [x] Tests in `rust/crates/*/tests`, with `client::subscribe_with` as the UI's stand-in.

### What the UI must do (Python worker)

Already done: `src/gamehail/engine_client.py` with `EngineClient`, `LocalEngine` (all but
samples, which stay in-process there), and `SocketEngine` with every command and the
resync logic (`_on_greeting`, `_on_event`, `_on_disconnect`, `_on_refused`, `backoff`).

To build:

- [x] `SocketEngine.start`, `close`, `_run`: the reader thread and reconnecting, as its
      docstring says.
- [x] `ui/app.py`, `ui/tray.py`, `ui/settings.py`, `ui/voicepicker.py`, `overlay.py`: take
      an `EngineClient` where they took the pipeline. `cmd_run` passes
      `LocalEngine(pipeline)`, so the Python daemon behaves as before.
- [x] `gamehail ui`: the attached UI. It must import no pipeline, model or audio module
      (`cli.py` imports `Pipeline` at the top today; make that lazy). Surface is `overlay`
      if `overlay.enabled`, else `tray`.
- [x] Dispatcher: `engine` events (tray text, icon), `changed` (refresh `status`; on
      `config` reload the config from `status.config` and apply the overlay settings,
      `corner` changed or not), `quit`.
- [x] Tray: labels from `status`; "Stop speaking", "Quit", "Move overlay" through the
      client.
- [x] Settings: Save is `save_patch` then `engine.reload()`; microphones from
      `engine.input_devices()`; microphone test, channel test and preview through the
      client on a worker thread when not `in_process`; `reload` after a download.
- [x] Hotkeys: when `hotkeys.enabled`, the UI process runs `HotkeyListener` with
      `engine.trigger`.
- [x] `scripts/gamehail-ui.service`: `After=gamehaild.service`,
      `Conflicts=gamehail.service`, `Restart=on-failure`.
- [x] Tests in `tests/`, against a fake engine that speaks the lines above; the existing
      UI tests keep passing with `LocalEngine` around their fake pipeline.

### File split

No file belongs to both. Neither worker installs, enables or starts a unit.

| Rust worker | Python worker | nobody |
|---|---|---|
| `rust/**` (crates, tests, `gamehaild.service`, `Cargo.lock`) | `src/gamehail/engine_client.py`, `src/gamehail/ui/**`, `src/gamehail/overlay.py`, `src/gamehail/cli.py` | `src/gamehail/pipeline.py`, `ipc.py`, `tts.py`, `stt.py`, `kokoro.py`, `voices.py`, `hotkeys.py`, `lab.py`, `capture/`, `backends/`, `games/` |
| | `scripts/gamehail-ui.service` (new) | `dev.gamehail.sdPlugin/**`, `scripts/gamehail.service` |
| | `tests/**` (Python) | this section, except to tick a box |

`src/gamehail/games/*.toml` are compiled into `gamehaild`; neither worker edits them. If
the Python worker needs a sample player outside Qt for `LocalEngine.say`, it goes in a new
file, not in `tts.py`.

### The switch

```
scripts/use-engine.sh status
scripts/use-engine.sh rust
scripts/use-engine.sh python
```

`rust` copies the release binary and espeak-ng's data to `~/.local/lib/gamehail/`, writes the
two unit files, stops the Python daemon and starts `gamehaild.service`, which brings
`gamehail-ui.service` with it. It then asks the engine for its status on the socket until both
speech models are loaded (`warmup`), watches that the UI stays up, and asks once more. If a
model does not load, the engine or the UI does not stay up, or you press Ctrl-C, the files are
put back and the engine that ran before is started. What starts at login follows the switch; if
nothing does, that stays so. It prints each file and each `systemctl` call, and builds nothing.

- The units conflict with `gamehail.service` and are ordered after it. `Conflicts=` alone gives
  no order: the new engine could find the old one still on the socket and exit, and the UI
  would attach to the Python daemon, stand down and stay down.
- `gamehail-ui.service` is not `PartOf=gamehaild.service`: a restart of the engine leaves
  the UI up, which keeps the overlay where it was dragged and is the reconnect path above.
- The tray's Quit ends both (`quit`), each exiting 0, so `Restart=on-failure` restarts neither.

The check does not cover the `claude` session, the microphone or the player.
`tests/test_use_engine.py` runs the script against a pretend `systemctl` in a private home.
**It has not been run on the real systemd**; `systemd-analyze verify` finds no fault with the
units.

## Phase 2 result

Measured 2026-12-23 with the game running, everything at idle priority, on a private socket:
the release `gamehaild` as the unit starts it with a separate `gamehail ui`, against
`gamehail run` from this branch with `stt.device = "cpu"`. The memory rows are not like for
like: `gamehaild.service` sets three `MALLOC_*` variables and `gamehail.service` does not; see
[Memory, like for like](#memory-like-for-like). Both had the shipped config with
Kokoro `af_heart`, offscreen windows, the same fake `claude` (answers at once), fake player
and fake microphone. Three runs each, alternating; load average 6 to 28. "After three" is
three spoken questions of 2.9 s with a one-sentence answer.

| | `gamehaild` + `gamehail ui` | Python daemon |
|---|---|---|
| engine memory, warmed (RSS + swap) | 483 to 485 MiB | 585 to 597 MiB, UI included |
| engine memory after three questions | 511, 533, 544 MiB | 956, 959, 1,027 MiB, UI included |
| after six | 527, 539, 553 MiB | 913, 918, 959 MiB |
| UI process | 46, 67, 68 MiB | in the above |
| **total after three** | **579 to 611 MiB** | **956 to 1,027 MiB** |
| idle CPU over 40 s, of one core | engine 0.00 to 0.03%, UI 0.07 to 0.12% | 0.10 to 0.17% |
| VRAM | 0 | 0 |
| start to answering on the socket | 0.03 s | 0.70 to 0.92 s |
| start to models and session warm | 0.45 to 0.54 s | 1.06 to 1.26 s |
| key release to first audio at the player, median of 18 | 1.25 s (1.01 to 1.51) | 1.36 s (1.10 to 4.63) |
| SIGTERM to exit | 0.06 to 0.11 s | 0.11 to 0.21 s |

The key-release times overlap; the slowest Python ones are from the run at load 28. Read them
as equal. Files were cached, so a first start after boot is slower for both.

### Memory, like for like

`MALLOC_ARENA_MAX=2 MALLOC_TRIM_THRESHOLD_=1000000 MALLOC_MMAP_THRESHOLD_=1000000` make glibc
hand freed memory back, in either engine. Measured 2026-12-24 without the game, same setup as
above, three runs each, alternating. RSS + swap in MiB, UI included on both sides (47 to 69 of
the Rust figures with the settings, 39 to 69 without):

| | after three questions | after six |
|---|---|---|
| Python daemon, as `gamehail.service` starts it | 1,011, 1,012, 1,018 | 910, 1,016, 1,019 |
| Python daemon with the settings | 803, 819, 828 | 713, 817, 823 |
| `gamehaild` + UI, as the units start them | 546, 580, 584 | 545, 579, 589 |
| `gamehaild` + UI without the settings | 726, 777, 794 | 727, 754, 781 |

After three questions, of the 427 to 472 MiB between the first and third row, 180 to 215 is the
settings and **about 240 (239 to 257) is the engine**. The settings may cost the Python daemon a
little time: median key release to first audio was 1.12 to 1.18 s with them, 0.95 to 0.99 s
without, though the machine was also busier in those runs.

The Python daemon can have its share without switching: `systemctl --user edit gamehail`, add

```ini
[Service]
Environment=MALLOC_ARENA_MAX=2 MALLOC_TRIM_THRESHOLD_=1000000 MALLOC_MMAP_THRESHOLD_=1000000
```

and restart it. `scripts/gamehail.service` does not set them, because the fallback stays as it
is. Not tried on the live daemon, nor with speech-to-text on the GPU.

### Is switching worth it?

**For speed, no. For memory, a little: try the settings above first.**

- You already have what the port was expected to bring. Your config runs speech-to-text on the
  CPU, so there is no VRAM left to win, and the installed onnxruntime is 1.32, so Kokoro is no
  longer slow. The time from key release to sound is the same, and `claude` is most of the
  wait in real use.
- What the engine itself gives is about **240 MiB less memory** after a few questions, on a
  machine that is swapping while the game runs. Another 180 to 215 MiB comes from three
  environment variables that the Python daemon can have today, with no switch and no merge.
  The live daemon, read from `/proc` without touching
  it, stood at 519 MiB (482 of it swapped out, 640 peak RSS) after an unknown number of
  questions, so your own saving may be smaller.
- The other gain is separation: the UI can crash or restart without losing the engine, and
  the engine without moving the overlay.
- It costs a C++ build of 10 to 15 minutes at idle priority, two processes instead of one, and
  an engine whose every feature exists twice. The Python venv is still needed, for the UI.
- Nothing the Python engine does is missing any more (see
  [Background reads and names](#background-reads-and-names-prewarmpy-namespy) and
  [After the merge](#after-the-merge)); what has only been tried with fakes is listed below.

### What was run

The release `gamehaild` with the real `gamehail ui`, offscreen, with a tray icon forced on:

- UI started before the engine; press, live microphone level, thinking, streaming and finished
  answer; pin by deck and unpin by tray; screenshot question; the squad route on both outputs;
  volume and voice changed in settings and heard in the next answer; microphone test; voice
  preview and channel test kept off the squad's output; mute; cancel; Stop speaking; engine
  killed mid-answer and restarted; UI killed and restarted mid-answer; a second UI; move
  overlay; Quit.
- With the real `claude` and the local codex, a handful of questions: "Where can I mine
  Quantainium near microTech?", spoken by a synthetic voice, was answered 3.2 s after key
  release, and Open Lab Page opened the mining map for it (in a fake browser).
- Nothing in either half had to be fixed for that. The missing order in the unit files is the
  one fault the integration found.

Not tried: a real microphone, speaker, voice, tray icon, notification, KWin overlay or
`/dev/input` key, and the switch itself.

### After the merge

2026-12-24, game closed: the release `gamehaild` and the real `gamehail ui` (offscreen) on a
private socket, a copy of the live config and module override, the real `claude` and the hosted
codex, fake players. Asked through the deck client, one run each, times from asking to the last
word:

| question | time | lookups | answer |
|---|---|---|---|
| Where can I get railgun ammo in Nyx? | 4.9 s | `where_to_buy` twice | Nothing in Nyx sells railgun ammo; the nearest is Cubby at Area 18 in Stanton (5,888) or any Pyro shop, with Seer's Canyon cheapest at 3,533. |
| What is the max craft of a K2 rifle? | 3.5 s | `item` | A max-quality K2 rifle does about 185 DPS, up from 154 base. |
| Where can I loot a Hellion pistol? | 4.8 s | `where_found` | In small weapon boxes almost anywhere, about 5 percent each in the common ones and under 1 percent in the rare ones. |
| Best place to sell laranite? | 1.1 s | none | Admin at Rod's Fuel 'N Supplies in Pyro pays the most, 9,400 per SCU. |
| Where can I buy an FS-9 LMG? (hosted URL on a dead port) | 3.4 s, swap and replay included | `where_to_buy` on the fallback | Orbituary in Bloom sells the FS-9 LMG for 7,029 aUEC, and it's the same price at the other Pyro gun shops. |

- The answers were not checked against the game. The laranite one has no lookup of its own:
  the warm-up question, which both engines ask, had just fetched laranite prices.
- Prewarm: 14 of 14 lookups in 4 s on a warm codex cache. Names: 40 ores and 80 plants learned
  over HTTP, the session restarted once, and the file equal to the live Python daemon's.
- Show Last Answer from the deck, then a right-click: the engine's pin ended, and the next press
  showed the answer again. The same in `gamehail run`, with a fake `claude`.
- The merge had left `run_ui` with a name that no longer exists, so neither `gamehail ui` nor
  `gamehail run` started with an overlay. Fixed.

As in the Python daemon, Cancel silences and hides what is there but does not stop `claude`:
if the answer is still being written, the rest of it comes back on screen and is spoken.

## Expected gain

Written before the port, kept for the record. [Phase 2 result](#phase-2-result) has what came of it.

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
