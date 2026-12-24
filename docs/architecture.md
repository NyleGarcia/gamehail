---
title: Architecture
tags: [architecture]
updated: 2026-12-23
---

# Architecture

The default engine is `gamehaild` (Rust, `rust/`) with `gamehail ui` attached to it; see
[rust-port](plans/specs/rust-port.md). The Python engine described here does the same work
in one process, `gamehail run`: three threads plus Qt.

1. **triggers** — the control socket (`ipc.py`) is the default one: a deck key,
   `gamehail ctl`, or any macro system sends `press` / `release`. The evdev listener
   (`hotkeys.py`) is the same thing from a keyboard or HOTAS button and is off unless
   `[hotkeys] enabled` is set, since it needs the `input` group. Both call
   `Pipeline.trigger()`, so neither path is privileged.
2. **query** (`pipeline.py`) — spawned per question. Transcribes the recorded audio,
   sends it to the backend, and forwards streamed text to speech and overlay. A
   non-blocking lock drops a second question while one is in flight.
3. **tts** (`tts.py`) — consumes finished sentences from a queue, synthesises each
   once, and writes the PCM to one `pw-play` per destination channel. Speech starts
   before Claude has finished writing, and the same answer can go to your headset and
   to voice comms at once (see [[audio-channels]]).
4. **Qt main thread** (`ui/app.py`) — owns every widget. A single `Dispatcher` polls
   the event queue every 50ms and feeds both the overlay and the tray; worker threads
   only ever put tuples on that queue. See [[ui]].

Capture is deliberately split: audio starts on key-down and stops on key-up, while the
screenshot is taken *on key-down* — the frame the player was looking at when they asked,
not the one after they finished the sentence.

See [[backend-modes]] for the Claude CLI wiring.

## Engine and UI as two processes

The Rust engine, `gamehaild`, does 1 to 3 and has no windows. (It reads the `[hotkeys]`
itself only while no UI is attached.) `gamehail ui` is 4 on its own,
attached over the control socket:

```
gamehaild  ── one connection: status, answer, key, level, … ──►  gamehail ui
(mic, whisper, claude, speech)  ◄── one connection per command ──  (overlay, tray, settings, hotkeys)
```

- The UI classes hold an `EngineClient` (`engine_client.py`) and never the pipeline.
  `gamehail run` gives them the pipeline in the same process, `gamehail ui` a socket.
- Commands have a connection each, so one that takes seconds (a microphone test, a voice
  sample) holds up nothing. The event connection reconnects by itself, and what the engine
  says on greeting puts the overlay back in step.
- The UI process must stay light. `tests/test_ui_attached.py` fails if it loads a model
  runtime, an audio library, numpy or CUDA.
- Config files are shared: the UI writes `config.local.toml` and asks the engine to reload.
- Next to the Python daemon, which has its own UI, `gamehail ui` ends.
- `scripts/use-engine.sh` switches between the two arrangements, and back if the new one does
  not answer.

The messages are in the [contract](plans/specs/rust-port.md#phase-2-contract), and
`tests/fake_engine.py` speaks them. How it looks to the user: [Tray and settings
UI](ui.md#attached-to-an-engine).

## Speech recognition

faster-whisper runs on CUDA when it can. Two things make that survivable:

* **CUDA libraries are preloaded by hand.** Arch ships no system cuBLAS, and the pip
  wheels put theirs under `site-packages/nvidia/*/lib`, which the dynamic loader does
  not search. `stt.preload_cuda_libraries()` dlopens each one with `RTLD_GLOBAL` before
  the model is built, which has the same effect as `LD_LIBRARY_PATH` without needing a
  wrapper script.
* **A missing GPU library surfaces late.** ctranslate2 builds the model happily and only
  needs cuBLAS on the first transcription, so a broken setup fails mid-question, not at
  startup. `Transcriber.transcribe` catches that, rebuilds on CPU int8 and answers the
  question rather than losing it.

`[stt] vocabulary` is passed as the decoder's initial prompt. Whisper has never seen
"laranite" and lands on "lara night" without it; the star-citizen profile carries 52
commodity, system, station and ship names.
