"""What the UI knows of the engine: one interface, two engines behind it.

The overlay, tray and settings window used to hold the `Pipeline` object and reach into
it. They take an :class:`EngineClient` instead:

- :class:`LocalEngine` wraps the pipeline of the Python all-in-one daemon (`gamehail run`),
  in the same process, exactly as before.
- :class:`NoEngine` is a settings window on its own (`gamehail settings`) with nothing to
  attach to: it edits the files, and tests the microphone and voices in this process.
- :class:`SocketEngine` talks to an engine in another process over the control socket:
  `gamehaild`, attached with `subscribe`. This is what `gamehail ui` runs on.

The wire format, with every command, reply and event as JSON, is the section "Phase 2
contract" in `docs/plans/specs/rust-port.md`; its Rust twin is
`rust/crates/gamehail-control/src/protocol.rs`. Keep the three in step.

This module imports nothing heavy: no Qt, no numpy, no model runtime, no pipeline. The
attached UI must stay a light process, so anything that needs audio or a model is asked of
the engine (`mic_test`, `say`, `input_devices`) and `LocalEngine` imports lazily.

Threads: `status`, `connected`, `key_held` and `mic_level` only read what is known and may be
called from anywhere. Everything else waits for the engine's reply when there is a socket in
between, so the UI calls it through `ui.jobs.Jobs`, never on the Qt thread. Events arrive on :attr:`EngineClient.events`, a queue of `(kind, payload)` string
pairs that one consumer (the UI dispatcher) drains on the Qt thread, as today.
"""

from __future__ import annotations

import abc
import dataclasses
import json
import logging
import os
import select
import socket
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from queue import Queue
from typing import Any

log = logging.getLogger(__name__)

#: The protocol generation this client is written for (`status.protocol`). The Python
#: daemon reports none, read as 1.
PROTOCOL = 2

#: Event kinds an engine only sends to a subscriber that asks for them.
EXTRA_EVENTS = ("key", "level", "changed", "card")

#: The seven kinds of the pipeline queue, which every subscriber gets.
CORE_EVENTS = ("status", "answer", "append", "hide", "move_overlay", "show_last", "quit")

#: Kinds a client puts on the queue itself; they never cross the socket.
#: `engine`: payload `online`, `offline` (nothing on the socket), `stalled` (something is, but
#: it does not answer) or `incompatible` (the Python daemon, which has its own UI).
LOCAL_EVENTS = ("engine",)

#: A level older than this is no level: the recording ended or the stream stalled.
LEVEL_STALE_S = 0.25

#: Seconds to wait before reconnecting, by attempt; the last one repeats.
BACKOFF_S = (0.25, 0.5, 1.0, 2.0, 5.0)

#: While a question is on screen and the stream says nothing for this long, ask the engine
#: whether it is still there. With no question up, nothing is ever asked.
WATCH_S = 5.0

#: How long it may take to answer that before it counts as stalled.
PROBE_S = 3.0


class EngineError(Exception):
    """The engine answered `{"ok": false, "error": ...}`; the message is its `error`."""


class EngineOffline(EngineError):
    """Nothing answers on the control socket (not started yet, restarting, gone)."""


class EngineStalled(EngineOffline):
    """Something holds the control socket but did not answer in time."""


class EngineUnsupported(EngineError):
    """The engine does not do this: `not supported yet`, or `unknown cmd '...'` from the
    Python daemon."""


# -- replies -----------------------------------------------------------------------


@dataclass(frozen=True)
class Status:
    """`status`, and the greeting of `subscribe`. Unknown keys are ignored, missing ones
    take these defaults, so a reply from either daemon of any age reads."""

    state: str = "idle"  # the last status text: "listening", "transcribing", "» question"
    game: str = ""
    game_name: str = ""
    busy: bool = False
    recording: bool = False
    muted: bool = False
    profile: str = "default"
    backend: str = ""  # "persistent" or "oneshot"
    model: str = ""  # what answers now: the game module's model, else the configured one
    question: str = ""
    answer: str = ""
    pinned: bool = False
    channels: tuple[str, ...] = ()  # names of the enabled channels
    routes: dict[str, list[str]] = field(default_factory=dict)
    # Phase 2; absent from the Python daemon.
    key_held: bool = False
    engine: str = ""  # "gamehaild"; LocalEngine says "python"
    protocol: int = 1
    config: str = ""  # the config file the engine runs on; "" if it does not say
    # Address of the pages for OBS, `failed: <why>`, or "" while they are off.
    obs: str = ""

    @classmethod
    def from_reply(cls, reply: dict[str, Any]) -> Status:
        names = {f.name for f in dataclasses.fields(cls)}
        values = {k: v for k, v in reply.items() if k in names}
        values["channels"] = tuple(values.get("channels") or ())
        values["routes"] = dict(values.get("routes") or {})
        values["protocol"] = int(values.get("protocol") or 1)
        return cls(**values)


@dataclass(frozen=True)
class ShowLast:
    """`show-last`: what toggling did. `state` is `pinned`, `hidden`, `no answer yet`,
    `shown in the tray`, or `no overlay running` when no UI is attached."""

    pinned: bool
    has_answer: bool
    state: str


@dataclass(frozen=True)
class LabPage:
    url: str
    name: str


@dataclass(frozen=True)
class Reloaded:
    """`reload`. `restart` lists config keys (`hotkeys.enabled`, `backend.mode`) whose
    saved value only a restart of the engine applies. `warnings`: what was cut or left out
    of the active game's advanced settings, in words."""

    restart: tuple[str, ...] = ()
    warnings: tuple[str, ...] = ()


@dataclass(frozen=True)
class InputDevice:
    """A microphone. `id` is what goes into `stt.input_device`; `name` is what to show.
    Ids are the engine's own (PipeWire node names in `gamehaild`, PortAudio names in the
    Python daemon), which is why the list comes from the engine."""

    id: str
    name: str


@dataclass(frozen=True)
class MicResult:
    """`mic-test`. `seconds` 0: no audio arrived. `text` "": no words recognised.
    `failed`: why transcription failed, "" if it did not."""

    peak: float
    seconds: float
    text: str = ""
    failed: str = ""


@dataclass(frozen=True)
class SampleResult:
    """`say`, ended. Not `played` and not `stopped`: the voice made no sound."""

    played: bool
    stopped: bool


@dataclass(frozen=True)
class PromptPart:
    """`source` is `built-in` (the game module), `server` (names the game's server taught),
    `player` (instructions and misheard words) or `notes` (what is said of the folder)."""

    source: str
    text: str


@dataclass(frozen=True)
class PromptView:
    """`prompt`. The parts one after the other are the prompt, to the letter."""

    game: str
    name: str
    parts: tuple[PromptPart, ...]
    notes: int = 0  # usable files in the knowledge folder
    heard_by_others: tuple[str, ...] = ()  # channels where the notes stay out of the answer
    warnings: tuple[str, ...] = ()  # what was cut or left out, `<setting>: <why>`

    @classmethod
    def from_reply(cls, reply: dict[str, Any]) -> PromptView:
        return cls(str(reply.get("game") or ""), str(reply.get("name") or ""),
                   tuple(PromptPart(str(p.get("from") or ""), str(p.get("text") or ""))
                         for p in reply.get("parts") or ()),
                   int(reply.get("notes") or 0), tuple(reply.get("heard_by_others") or ()),
                   tuple(reply.get("warnings") or ()))


@dataclass(frozen=True)
class Lookup:
    tool: str  # `uex_commodity_prices`
    args: dict[str, Any] = field(default_factory=dict)


@dataclass(frozen=True)
class Tried:
    """`try`, answered."""

    question: str  # with the misheard words put right
    answer: str
    lookups: tuple[Lookup, ...] = ()  # those that worked, in order
    files: tuple[str, ...] = ()  # notes that were opened
    seconds: float = 0.0
    warnings: tuple[str, ...] = ()

    @classmethod
    def from_reply(cls, reply: dict[str, Any]) -> Tried:
        return cls(str(reply.get("question") or ""), str(reply.get("answer") or ""),
                   tuple(Lookup(str(c.get("tool") or ""), dict(c.get("args") or {}))
                         for c in reply.get("lookups") or ()),
                   tuple(reply.get("files") or ()), float(reply.get("seconds") or 0.0),
                   tuple(reply.get("warnings") or ()))


# -- the interface -----------------------------------------------------------------


class EngineClient(abc.ABC):
    """Everything `ui/` and `overlay.py` may ask of the engine."""

    #: `(kind, payload)` pairs for the UI dispatcher: :data:`CORE_EVENTS`, `changed`
    #: (payload `config`, `muted` or `game`: call :meth:`refresh`), and
    #: :data:`LOCAL_EVENTS`. `key` and `level` are not queued; see :meth:`key_held` and
    #: :meth:`mic_level`.
    events: Queue

    #: Whether there is no socket in between: calls are immediate, and the engine, if there
    #: is one, shares the UI's config object and reads the hotkeys itself.
    in_process: bool = False

    # -- lifetime ----------------------------------------------------------
    def start(self) -> None:
        """Begin delivering events. Returns at once; never raises for an absent engine."""

    def close(self) -> None:
        """Stop delivering events and let go of the socket. The engine keeps running."""

    @property
    @abc.abstractmethod
    def connected(self) -> bool:
        """Whether commands can reach the engine right now."""

    # -- state -------------------------------------------------------------
    @abc.abstractmethod
    def status(self) -> Status:
        """The last known status, without asking: the greeting, kept current in `state`
        by the events since. For labels painted often. Defaults while offline."""

    @abc.abstractmethod
    def refresh(self) -> Status:
        """Ask for the status now (a few ms) and keep it. For the tray menu as it opens
        and after a `changed` event. Offline: returns the last known one, does not raise."""

    @abc.abstractmethod
    def key_held(self) -> bool:
        """Whether a push-to-talk key is down right now (the overlay's `key_held`)."""

    @abc.abstractmethod
    def mic_level(self) -> float | None:
        """How loud the microphone is, 0..1, or None while nothing records or nothing
        has arrived yet (the overlay's `mic_level`, polled every 45 ms while listening).
        Costs nothing to call: it reads a value the event stream keeps."""

    # -- keys and questions ------------------------------------------------
    @abc.abstractmethod
    def trigger(self, action: str, pressed: bool) -> None:
        """Key down or up for `ask_voice`, `ask_screen`, `ask_broadcast` or `cancel`.
        The evdev hotkey listener of an attached UI calls this."""

    @abc.abstractmethod
    def ask(self, text: str, route: str | None = None,
            channels: list[str] | None = None) -> None:
        """Ask a typed question; returns at once, the answer arrives as events."""

    @abc.abstractmethod
    def cancel(self) -> None:
        """Stop speaking and take the overlay down."""

    @abc.abstractmethod
    def stop_speaking(self) -> None:
        """Stop speaking; the overlay stays (the tray's "Stop speaking")."""

    @abc.abstractmethod
    def reset(self) -> None:
        """Drop the warm session and warm a new one (the tray's "New context")."""

    @abc.abstractmethod
    def set_muted(self, muted: bool) -> None:
        """Mute or unmute speech until the next reload; muting stops speech in flight."""

    @abc.abstractmethod
    def toggle_last_answer(self) -> ShowLast:
        """Pin the last finished answer on the overlay, or take it down."""

    @abc.abstractmethod
    def move_overlay(self) -> None:
        """Have the overlay shown so it can be dragged. The `move_overlay` event comes
        back on the queue; do not show it directly, or the engine keeps a pinned answer.
        Offline, a :class:`SocketEngine` queues the event itself."""

    def overlay_moved(self) -> None:
        """The dispatcher saw `move_overlay`. Only the in-process pipeline needs telling
        (the move box replaces a pinned answer); `gamehaild` knows already."""

    def overlay_dismissed(self) -> None:
        """The user right-clicked the overlay away. An answer pinned on it is no longer
        up, so the next :meth:`toggle_last_answer` has to show it, not "hide" it."""

    @abc.abstractmethod
    def open_page(self) -> LabPage:
        """Open the lab page for what was just asked about. May block for seconds; the
        error says why there is nothing to open."""

    # -- configuration -----------------------------------------------------
    @abc.abstractmethod
    def reload(self) -> Reloaded:
        """Have the engine read the config files again and apply what can change live.
        The settings window calls this after `config.save_patch`, and after a voice
        download. A `changed` `config` event follows for every attached UI."""

    def sync_config(self, cfg) -> None:
        """Bring the UI's own config object up to date after a `changed` `config` event.
        Only reads files. In-process the engine has already done it: the object is shared."""

    def voices_changed(self) -> None:
        """Voices were downloaded: an engine that remembers the list looks again."""

    @abc.abstractmethod
    def quit(self) -> None:
        """Quit all of gamehail: the engine, and through its `quit` event every UI.
        Offline, only this UI quits."""

    # -- settings window helpers (these block: call them off the Qt thread) ---
    @abc.abstractmethod
    def input_devices(self) -> list[InputDevice]:
        """The microphones the engine can record from."""

    @abc.abstractmethod
    def mic_test(self, device: str = "", seconds: float = 3.0) -> MicResult:
        """Record `seconds` from `device` ("" is the system default) and transcribe.
        Blocks for the recording and the transcription. Raises :class:`EngineError` when
        the microphone cannot be opened or another test is running."""

    @abc.abstractmethod
    def say(self, sentences: list[str], *, target: str = "default",
            app_name: str = "gamehail-preview", volume: float = 1.0, voice: str = "",
            length_scale: float | None = None, peak: float | None = None) -> SampleResult:
        """Speak a sample on one output and return when it ends: the voice preview and
        the channel test. `voice` "" is the configured default; `length_scale` and `peak`
        None are as configured. Blocks until the sample ends or is stopped. Raises
        :class:`EngineError` with the reason nothing can be spoken."""

    @abc.abstractmethod
    def stop_sample(self) -> None:
        """End the sample that is playing; its `say` returns with `stopped`."""

    # -- the Advanced tab (these block as well) ----------------------------
    #
    # `advanced` is a draft of `[advanced.<game>]`: the keys it has win over the saved ones,
    # each as a whole. `game` "" is the active one.
    @abc.abstractmethod
    def prompt(self, game: str = "", advanced: dict[str, Any] | None = None) -> PromptView:
        """The prompt as it is used, or would be with these settings. Quick, unless the
        knowledge folder is slow (2 s at most)."""

    @abc.abstractmethod
    def try_question(self, question: str, game: str = "",
                     advanced: dict[str, Any] | None = None) -> Tried:
        """Answer a typed question with these settings: no speech, nothing on the overlay,
        the conversation untouched. Blocks for some seconds, 60 at most. One at a time.
        Raises :class:`EngineError` with the reason: `cancelled` after :meth:`stop_trying`."""

    @abc.abstractmethod
    def stop_trying(self) -> None:
        """End the question being tried, if any: its `try_question` raises."""

    def samples_done(self) -> None:
        """The window that plays samples was closed: free what only they needed."""
        self.stop_sample()


# -- in-process: the Python all-in-one daemon ----------------------------------------


def adopt_config(cfg, fresh) -> None:
    """Copy what the files say now into a config object the UI already holds.

    In place, because the overlay holds `cfg.overlay` itself. Whether there is an overlay
    window and a tray icon was settled at startup and is left alone.
    """
    fixed = {("overlay", "enabled"), ("ui", "tray")}
    for section in ("backend", "hotkeys", "stt", "tts", "screen", "overlay", "ui", "games",
                    "lab", "obs"):
        old, new = getattr(cfg, section), getattr(fresh, section)
        for f in dataclasses.fields(old):
            if (section, f.name) not in fixed:
                setattr(old, f.name, getattr(new, f.name))
    cfg.advanced = fresh.advanced
    cfg.path, cfg.profile = fresh.path, fresh.profile


def _local_input_devices() -> list[InputDevice]:
    from .capture.audio import input_devices

    return [InputDevice(name, name) for name in input_devices()]


def _local_mic_test(cfg, transcriber, device: str, seconds: float) -> MicResult:
    """Record and transcribe in this process; `transcriber()` is only called for audio."""
    from .capture.audio import Recorder

    seconds = min(10.0, max(0.5, seconds))
    recorder = Recorder(cfg.stt.samplerate, seconds + 2.0, device or None)
    try:
        recorder.start()
    except Exception as exc:  # a bad device is the answer, not a fault
        raise EngineError(f"could not open this microphone: {exc}") from exc
    time.sleep(seconds)
    audio = recorder.stop()
    if audio.size == 0:
        return MicResult(0.0, 0.0)
    peak = float(abs(audio).max())
    length = audio.size / cfg.stt.samplerate
    try:
        return MicResult(peak, length, transcriber().transcribe(audio) or "")
    except Exception as exc:  # noqa: BLE001 - shown in the window
        return MicResult(peak, length, failed=str(exc))


def _drafted(call, *args) -> dict[str, Any]:
    from .drafts import DraftError

    try:
        return call(*args)
    except DraftError as exc:
        raise EngineError(str(exc)) from exc


class LocalEngine(EngineClient):
    """The pipeline in this process. What each method does is what `ui/` did directly."""

    in_process = True

    def __init__(self, pipeline):
        self.pipeline = pipeline
        self.events = pipeline.events
        cfg = pipeline.cfg
        self._started_with = {"hotkeys.enabled": cfg.hotkeys.enabled,
                              "backend.mode": cfg.backend.mode}
        self._mic_test = threading.Lock()
        self._samples = None

    @property
    def connected(self) -> bool:
        return True

    def status(self) -> Status:
        pipe = self.pipeline
        return Status.from_reply({
            **pipe.status(), "key_held": self.key_held(), "engine": "python",
            "protocol": 1, "config": str(pipe.cfg.path or ""),
        })

    refresh = status

    def key_held(self) -> bool:
        # Not recorder.active: that lags behind "listening" while the microphone opens.
        return bool(self.pipeline._press_at)

    def mic_level(self) -> float | None:
        return self.pipeline.recorder.level

    def trigger(self, action: str, pressed: bool) -> None:
        self.pipeline.trigger(action, pressed)

    def ask(self, text: str, route: str | None = None,
            channels: list[str] | None = None) -> None:
        pipe = self.pipeline
        channels = channels or pipe.route_for(route or "ask_voice")
        pipe.events.put(("status", f"» {text}"))
        threading.Thread(target=pipe.ask, args=(text, None, channels), name="ui-ask",
                         daemon=True).start()

    def cancel(self) -> None:
        self.pipeline.trigger("cancel", True)

    def stop_speaking(self) -> None:
        self.pipeline.speaker.cancel()

    def reset(self) -> None:
        self.pipeline.reset_backend()

    def set_muted(self, muted: bool) -> None:
        self.pipeline.speaker.cfg.enabled = not muted
        if muted:
            self.pipeline.speaker.cancel()
        self.events.put(("changed", "muted"))

    def toggle_last_answer(self) -> ShowLast:
        return ShowLast(**self.pipeline.toggle_last_answer())

    def move_overlay(self) -> None:
        self.events.put(("move_overlay", ""))

    def overlay_moved(self) -> None:
        self.pipeline.pinned = False

    def overlay_dismissed(self) -> None:
        self.pipeline.pinned = False

    def open_page(self) -> LabPage:
        from .lab import LabError

        try:
            return LabPage(**self.pipeline.open_page())
        except LabError as exc:
            raise EngineError(str(exc)) from exc

    def reload(self) -> Reloaded:
        """Read the files again into the live config, as the settings window's
        `_apply_live` did from its widgets. `overlay.enabled` is left alone: the window
        exists or not since startup, and the pipeline pins by that flag."""
        from . import config as cfgmod

        pipe, cfg = self.pipeline, self.pipeline.cfg
        fresh = cfgmod.load(cfg.path, cfg.profile)
        if pipe.module is not None:
            pipe.channels_change(fresh.tts)
        for name in ("channels", "voice_model", "length_scale", "peak", "routes", "enabled"):
            setattr(cfg.tts, name, getattr(fresh.tts, name))
        cfg.stt.input_device = fresh.stt.input_device
        cfg.screen.enabled = fresh.screen.enabled
        cfg.hotkeys.enabled = fresh.hotkeys.enabled
        cfg.games.override = fresh.games.override
        # The user's values first, then the module's and the advanced settings on top, as at
        # startup.
        if pipe.module is not None:
            fresh.backend.add_dirs = [d for d in fresh.backend.add_dirs if d != fresh.work_dir]
            pipe.set_own_backend(fresh.backend)
        cfg.advanced = fresh.advanced
        pipe.refresh_module(force=True)
        warnings: tuple[str, ...] = ()
        if pipe.module is not None:
            pipe.settings_changed()
            warnings = pipe.problems
        pipe.recorder.device = cfg.stt.input_device or None
        for f in dataclasses.fields(cfg.overlay):
            if f.name != "enabled":
                setattr(cfg.overlay, f.name, getattr(fresh.overlay, f.name))
        self.events.put(("changed", "config"))
        now = {"hotkeys.enabled": fresh.hotkeys.enabled, "backend.mode": fresh.backend.mode}
        return Reloaded(tuple(k for k, v in now.items() if v != self._started_with[k]),
                        warnings)

    def prompt(self, game: str = "", advanced: dict[str, Any] | None = None) -> PromptView:
        return PromptView.from_reply(_drafted(self.pipeline.prompt, game, advanced))

    def try_question(self, question: str, game: str = "",
                     advanced: dict[str, Any] | None = None) -> Tried:
        return Tried.from_reply(_drafted(self.pipeline.try_question, question, game, advanced))

    def stop_trying(self) -> None:
        self.pipeline.trials.stop()

    def quit(self) -> None:
        self.events.put(("quit", ""))

    def input_devices(self) -> list[InputDevice]:
        return _local_input_devices()

    def mic_test(self, device: str = "", seconds: float = 3.0) -> MicResult:
        if not self._mic_test.acquire(blocking=False):
            raise EngineError("a microphone test is already running")
        try:
            return _local_mic_test(self.pipeline.cfg, lambda: self.pipeline.transcriber,
                                   device, seconds)
        finally:
            self._mic_test.release()

    def say(self, sentences: list[str], **how) -> SampleResult:
        from .samples import SamplePlayer

        self._samples = self._samples or SamplePlayer()
        # The daemon's loaded Kokoro, if it has one, instead of a second copy.
        return self._samples.say(self.pipeline.cfg.tts, sentences, **how,
                                 kokoro=getattr(self.pipeline.speaker, "_kokoro", None))

    def stop_sample(self) -> None:
        if self._samples is not None:
            self._samples.stop()

    def samples_done(self) -> None:
        if self._samples is not None:
            self._samples.release()


# -- no engine: the settings window by itself ------------------------------------------


class NoEngine(EngineClient):
    """`gamehail settings` with no `gamehaild` to attach to. Saving writes the files; the
    microphone test and the samples run in this process and load what they need."""

    in_process = True
    connected = False

    def __init__(self, cfg):
        self.cfg = cfg
        self.events = Queue()
        self._samples = None
        self._tries = None
        self._lock = threading.Lock()

    def _refuse(self, *_args, **_kwargs):
        raise EngineOffline("gamehail is not running")

    trigger = ask = cancel = stop_speaking = reset = set_muted = _refuse
    toggle_last_answer = move_overlay = open_page = _refuse

    def _draft(self, game: str, advanced: dict[str, Any] | None):
        from . import drafts, gamemodules

        games = self.cfg.games
        active = gamemodules.resolve(games.default, games.auto_switch, games.override or None)
        return drafts.draft(self.cfg, self.cfg.backend, active, game, advanced or {})

    def prompt(self, game: str = "", advanced: dict[str, Any] | None = None) -> PromptView:
        from . import drafts

        return PromptView.from_reply(_drafted(
            lambda: drafts.view(self.cfg, self._draft(game, advanced))))

    def try_question(self, question: str, game: str = "",
                     advanced: dict[str, Any] | None = None) -> Tried:
        return Tried.from_reply(_drafted(
            self._trials().run, lambda: self._draft(game, advanced), question))

    def stop_trying(self) -> None:
        self._trials().stop()

    def _trials(self):
        from .drafts import Trials

        with self._lock:
            self._tries = self._tries or Trials()
            return self._tries

    def status(self) -> Status:
        return Status()

    refresh = status

    def key_held(self) -> bool:
        return False

    def mic_level(self) -> float | None:
        return None

    def reload(self) -> Reloaded:
        from . import config as cfgmod

        adopt_config(self.cfg, cfgmod.load(self.cfg.path, self.cfg.profile))
        return Reloaded()

    def quit(self) -> None:
        self.events.put(("quit", ""))

    def input_devices(self) -> list[InputDevice]:
        return _local_input_devices()

    def mic_test(self, device: str = "", seconds: float = 3.0) -> MicResult:
        def transcriber():
            from .stt import Transcriber

            return Transcriber(self.cfg.stt)

        return _local_mic_test(self.cfg, transcriber, device, seconds)

    def say(self, sentences: list[str], **how) -> SampleResult:
        from .samples import SamplePlayer

        self._samples = self._samples or SamplePlayer()
        return self._samples.say(self.cfg.tts, sentences, **how)

    def stop_sample(self) -> None:
        if self._samples is not None:
            self._samples.stop()

    def samples_done(self) -> None:
        if self._samples is not None:
            self._samples.release()


# -- over the socket: gamehaild ------------------------------------------------------


def default_socket_path() -> Path:
    """`GAMEHAIL_SOCKET`, else `$XDG_RUNTIME_DIR/gamehail.sock` (as `ipc.py`, which this
    module does not import: it pulls in the lab code)."""
    override = os.environ.get("GAMEHAIL_SOCKET")
    if override:
        return Path(override)
    runtime = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
    return Path(runtime) / "gamehail.sock"


def subscribe_line(ui: str = "", events: tuple[str, ...] = EXTRA_EVENTS) -> dict[str, Any]:
    """The `subscribe` command of a UI. `ui` is `overlay` if this process has an overlay
    window, `tray` if it only has the tray icon, "" for an observer."""
    msg: dict[str, Any] = {"cmd": "subscribe"}
    if ui:
        msg["ui"] = ui
    if events:
        msg["events"] = list(events)
    return msg


def backoff(attempt: int) -> float:
    """Seconds to wait before reconnect number `attempt` (0 is the first retry)."""
    return BACKOFF_S[min(max(attempt, 0), len(BACKOFF_S) - 1)]


class SocketEngine(EngineClient):
    """An engine in another process.

    Commands each use a connection of their own, one line out and one line back, like
    the deck plugin: no reply can be confused with an event, and a command that takes
    seconds (`mic_test`, `say`, `open_page`) holds up nothing else.

    Events come from one long-lived `subscribe` connection read by a thread, which
    reconnects for as long as it takes (:data:`BACKOFF_S`):

    - the first line of a connection goes to :meth:`_on_greeting`, or, when `ok` is
      false, to :meth:`_on_refused`;
    - every later line goes to :meth:`_on_event`;
    - end of file, a read error or a failed connect goes to :meth:`_on_disconnect`.

    The sending side stays open: the engine takes end-of-file from a UI as the UI having
    gone. An idle engine sends nothing at all, so there is no read timeout, except while a
    question is on screen. Then a stream quiet for :data:`WATCH_S` has the engine asked for
    its status, and one that is frozen, or that has moved on without saying so, cannot leave
    the overlay stuck.
    """

    def __init__(self, path: Path | None = None, ui: str = "", timeout: float = 5.0):
        self.path = path or default_socket_path()
        self.ui = ui  # "overlay", "tray" or ""
        self.timeout = timeout
        self.events: Queue = Queue()
        self._lock = threading.Lock()
        self._status = Status()
        self._connected = False
        self._granted: frozenset[str] = frozenset()
        self._key_held = False
        self._level: float | None = None
        self._level_at = 0.0
        self._streaming = False  # an answer is open: "answer ''" seen, its close not yet
        self._replayed = False  # a "» question" was replayed: its "answer ''" may be past
        self._early_card = ""  # came while `_replayed`
        self._quitting = False  # the engine agreed to quit: its going away ends this UI too
        self._announced = ""  # the last `engine` event queued
        self._sock: socket.socket | None = None
        self._thread: threading.Thread | None = None
        self._closed = threading.Event()
        #: Set by :meth:`_on_refused`: the socket belongs to a daemon without
        #: `subscribe` (the Python one, which has its own UI). Do not reconnect.
        self.incompatible = ""

    # -- lifetime ------------------------------------------------------------
    def start(self) -> None:
        if self._thread is None:
            self._thread = threading.Thread(target=self._run, name="engine-events",
                                            daemon=True)
            self._thread.start()

    def close(self) -> None:
        self._closed.set()
        sock = self._sock
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)  # wakes a blocked read, unlike close()
            except OSError:
                pass
        if self._thread is not None and self._thread is not threading.current_thread():
            self._thread.join(timeout=1.0)

    # -- the reader thread ---------------------------------------------------
    def _run(self) -> None:
        attempt = 0
        while not self._closed.is_set():
            how = "offline"
            self._connected = False
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                    self._sock = sock
                    self._follow(sock)
            except (TimeoutError, EngineStalled):
                how = "stalled"
            except (OSError, EngineError) as exc:
                log.debug("engine stream: %s", exc)
            except Exception:  # noqa: BLE001 - this thread is all that ever reconnects
                log.exception("engine stream failed")
            finally:
                self._sock = None
            if self._closed.is_set() or self.incompatible:
                return
            if self._connected:  # it had greeted us
                attempt = 0
            self._on_disconnect(how)
            self._closed.wait(backoff(attempt))
            attempt += 1

    def _follow(self, sock: socket.socket) -> None:
        """One connection, until it ends. Raises on anything but an end of file."""
        sock.settimeout(self.timeout)
        sock.connect(str(self.path))
        sock.sendall((json.dumps(subscribe_line(self.ui)) + "\n").encode())
        buffer = bytearray()
        greeting = self._read(sock, buffer)
        if greeting is None:
            return
        if not greeting.get("ok"):
            self._on_refused(greeting)
            return
        self._on_greeting(greeting)
        while not self._closed.is_set():
            sock.settimeout(WATCH_S if self._waiting() else None)
            try:
                event = self._read(sock, buffer)
            except TimeoutError:
                self._check_on_it(sock)
                continue
            if event is None:
                return
            if "kind" in event:
                self._on_event(str(event["kind"]), str(event.get("payload") or ""))

    @staticmethod
    def _read(sock: socket.socket, buffer: bytearray) -> dict[str, Any] | None:
        """The next object on the stream, or None at its end. A line that is not one is
        dropped: it says nothing about the lines after it."""
        while True:
            end = buffer.find(b"\n")
            if end < 0:
                chunk = sock.recv(65536)
                if not chunk:
                    return None
                buffer += chunk
                continue
            line = bytes(buffer[:end])
            del buffer[:end + 1]
            try:
                value = json.loads(line)
            except ValueError:
                value = None
            if isinstance(value, dict):
                return value
            log.warning("ignored a line from the engine: %.80r", line)

    def _check_on_it(self, sock: socket.socket) -> None:
        """A question is on screen and nothing has come for a while: normal while Claude
        thinks. Raises if the engine does not answer; takes the overlay down if the
        engine turns out to be doing nothing."""
        status = Status.from_reply(self.request({"cmd": "status"}, timeout=PROBE_S))
        if select.select([sock], [], [], 0)[0]:
            return  # it spoke after all, and that is newer than this
        if status.key_held or not self._at_rest(status):
            return
        with self._lock:
            self._key_held, self._level = False, None
            self._streaming = self._replayed = False
            self._status = status
        self.events.put(("hide", ""))

    @staticmethod
    def _at_rest(status: Status) -> bool:
        """No question in progress. "listening" with no key down is a question that was
        dropped, unless the engine is busy with the one before it."""
        return (status.state in ("", "idle")
                or status.state.startswith("listening") and not status.key_held
                and not status.busy)

    @property
    def connected(self) -> bool:
        return self._connected

    # -- what the reader thread calls ----------------------------------------
    def _on_greeting(self, reply: dict[str, Any]) -> None:
        """The first line of a subscription, `ok` true: adopt the engine's state.

        Queues `engine online` and `changed config` (the UI reloads its config if
        `status.config` or `profile` is not what it has, and repaints the tray), then
        puts the overlay where the engine is: a question in progress is shown again, and
        a "Listening" whose key is no longer down is taken away rather than replayed.
        """
        status = Status.from_reply(reply)
        with self._lock:
            was_active = self._active()
            self._status = status
            self._granted = frozenset(reply.get("events") or ())
            self._key_held = status.key_held
            self._level, self._streaming, self._early_card = None, False, ""
            self._replayed = status.state.startswith("»")
            self._connected = True
        self._announce("online")
        self.events.put(("changed", "config"))
        idle = status.state in ("", "idle")
        abandoned = status.state.startswith("listening") and not status.key_held
        if not idle and not abandoned:
            self.events.put(("status", status.state))
        elif was_active or abandoned:
            self.events.put(("hide", ""))

    def _on_refused(self, reply: dict[str, Any]) -> None:
        """The first line of a subscription, `ok` false. `unknown cmd 'subscribe'` is the
        Python daemon: it has its own UI, so this one says so and stands down (`gamehail
        ui` exits 0). After any other error the connection is over, like a failed one."""
        error = str(reply.get("error") or "refused")
        if error.startswith("unknown cmd"):
            self.incompatible = error
            self._connected = False
            self._announce("incompatible")
        else:
            log.warning("the engine refused the UI: %s", error)

    def _announce(self, state: str) -> None:
        if state != self._announced:
            self._announced = state
            self.events.put(("engine", state))

    def _on_event(self, kind: str, payload: str) -> None:
        """One `{"kind": ..., "payload": ...}` line.

        `level` and `key` only update what :meth:`mic_level` and :meth:`key_held` return:
        at 22 a second they must not wake the Qt thread. `quit` is passed on only when
        the user asked for everything to quit (payload `user`); an engine merely going
        away is a disconnect. Everything else is queued as it is, unknown kinds too.
        """
        if kind == "level":
            try:
                level = min(1.0, max(0.0, float(payload))) if payload else None
            except ValueError:
                level = None
            self._level, self._level_at = level, time.monotonic()
            return
        if kind == "key":
            self._key_held = payload == "down"
            if not self._key_held:
                self._level = None
            return
        if kind == "quit":
            if payload == "user":
                self.events.put(("quit", ""))
            return
        if self._replayed:
            # Attached to a question already being answered. If its opening event went by
            # before we came, the overlay would keep the answer behind "Thinking…".
            if kind == "card":  # the one that is up, sent on attaching
                self._early_card = payload
                return
            self._replayed = False
            if kind in ("append", "status") or (kind == "answer" and payload):
                self._streaming = True
                self.events.put(("answer", ""))
            if self._early_card:  # after what opens its answer, or it would go with that
                self.events.put(("card", self._early_card))
                self._early_card = ""
        with self._lock:
            state = self._status.state
            if kind == "status":
                state = payload
                if "key" not in self._granted:  # an engine without key events
                    self._key_held = payload.startswith("listening")
            elif kind == "hide" or (kind == "answer" and payload):
                state, self._streaming = "idle", False
            elif kind in ("answer", "append"):
                self._streaming = True
            pinned = self._status.pinned
            if kind == "show_last":
                pinned = bool(payload) and self.ui == "overlay"
            elif kind in CORE_EVENTS:
                pinned = False
            if (state, pinned) != (self._status.state, self._status.pinned):
                self._status = dataclasses.replace(self._status, state=state, pinned=pinned)
        self.events.put((kind, payload))

    def _on_disconnect(self, how: str = "offline") -> None:
        """The stream ended or could not be opened. Queues `engine` `how` once per
        outage, and `hide` if a question or a pinned answer was on screen: no closing
        event will come for the one, and no key can take down the other."""
        with self._lock:
            was_active = self._active()
            self._connected = False
            self._key_held, self._level = False, None
            self._streaming = self._replayed = False
            self._status = dataclasses.replace(
                self._status, state="idle", busy=False, recording=False, key_held=False,
                pinned=False)
        if was_active:
            self.events.put(("hide", ""))
        if self._quitting:
            self._closed.set()  # it is not coming back, and neither are we
            self.events.put(("quit", ""))
        self._announce(how)

    def _waiting(self) -> bool:
        """Whether something more has to come from the engine to end what is on screen."""
        return (self._key_held or self._streaming
                or self._status.state not in ("", "idle"))

    def _active(self) -> bool:
        return self._waiting() or self._status.pinned

    # -- commands --------------------------------------------------------------
    def request(self, msg: dict[str, Any], timeout: float | None = None) -> dict[str, Any]:
        """Send one command on its own connection and return its reply object.

        Raises :class:`EngineOffline` when nothing answers, :class:`EngineUnsupported`
        for `not supported yet` and `unknown cmd ...`, :class:`EngineError` for any
        other `{"ok": false}`.
        """
        timeout = self.timeout if timeout is None else timeout
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(timeout)
                sock.connect(str(self.path))
                sock.sendall((json.dumps(msg) + "\n").encode())
                with sock.makefile("rb") as stream:
                    line = stream.readline()
        except TimeoutError as exc:
            raise EngineStalled("the engine is not answering") from exc
        except OSError as exc:
            raise EngineOffline("the engine is not running") from exc
        if not line:
            raise EngineOffline("the engine closed the connection")
        try:
            reply = json.loads(line.decode())
        except ValueError as exc:
            raise EngineError(f"bad reply: {exc}") from exc
        if not isinstance(reply, dict) or not reply.get("ok"):
            error = str(reply.get("error") if isinstance(reply, dict) else reply)
            if error == "not supported yet" or error.startswith("unknown cmd"):
                raise EngineUnsupported(error)
            raise EngineError(error)
        return reply

    def status(self) -> Status:
        return self._status

    def refresh(self) -> Status:
        try:
            status = Status.from_reply(self.request({"cmd": "status"}, timeout=1.0))
        except EngineError:
            return self._status
        with self._lock:
            if self._connected:
                # The stream is ahead of this reply, or will be in a moment.
                status = dataclasses.replace(status, state=self._status.state)
            self._status = status
        return status

    def key_held(self) -> bool:
        return self._key_held

    def mic_level(self) -> float | None:
        if not self._key_held or time.monotonic() - self._level_at > LEVEL_STALE_S:
            return None
        return self._level

    def trigger(self, action: str, pressed: bool) -> None:
        if action == "cancel":
            if pressed:
                self.request({"cmd": "cancel"})
            return
        self.request({"cmd": "press" if pressed else "release", "action": action})

    def ask(self, text: str, route: str | None = None,
            channels: list[str] | None = None) -> None:
        msg: dict[str, Any] = {"cmd": "ask", "text": text}
        if route:
            msg["route"] = route
        if channels:
            msg["channels"] = list(channels)
        self.request(msg)

    def cancel(self) -> None:
        self.request({"cmd": "cancel"})

    def stop_speaking(self) -> None:
        self.request({"cmd": "cancel", "speech_only": True})

    def reset(self) -> None:
        self.request({"cmd": "reset"})

    def set_muted(self, muted: bool) -> None:
        self.request({"cmd": "mute", "on": bool(muted)})

    def toggle_last_answer(self) -> ShowLast:
        reply = self.request({"cmd": "show-last"})
        return ShowLast(bool(reply.get("pinned")), bool(reply.get("has_answer")),
                        str(reply.get("state") or ""))

    def move_overlay(self) -> None:
        try:
            self.request({"cmd": "move-overlay"})
        except EngineOffline:
            # Nothing to pin while the engine is away, and the box is this UI's own.
            self.events.put(("move_overlay", ""))

    def overlay_dismissed(self) -> None:
        # Not show-last: that is a toggle, and would put the answer back up if a question
        # or another UI had ended the pin meanwhile.
        self.request({"cmd": "unpin"})

    def open_page(self) -> LabPage:
        reply = self.request({"cmd": "open-page"}, timeout=30.0)
        return LabPage(str(reply.get("url") or ""), str(reply.get("name") or ""))

    def reload(self) -> Reloaded:
        told = False
        try:
            reply = self.request({"cmd": "reload"}, timeout=15.0)
            told = self._connected and "changed" in self._granted
        finally:
            if not told:  # no event will come back, and this UI has new settings too
                self.events.put(("changed", "config"))
        return Reloaded(tuple(reply.get("restart") or ()), tuple(reply.get("warnings") or ()))

    def sync_config(self, cfg) -> None:
        """Read the files the engine runs on, so both halves use the same layers."""
        from . import config as cfgmod

        status = self._status
        path = Path(status.config) if status.config else cfg.path
        profile = status.profile if status.config else cfg.profile
        try:
            adopt_config(cfg, cfgmod.load(path, profile))
        except (OSError, ValueError, TypeError) as exc:
            log.warning("kept the settings as they were: %s", exc)

    def voices_changed(self) -> None:
        muted = self.refresh().muted
        self.reload()
        if muted:  # which a reload undoes
            self.set_muted(True)

    def quit(self) -> None:
        try:
            self.request({"cmd": "quit"}, timeout=2.0)
        except EngineError:
            pass  # offline, or an engine that cannot be told: this UI still goes
        else:
            self._quitting = True
            if self._connected:
                return  # `quit` comes back on the stream, or the stream ends
        self.events.put(("quit", ""))

    def input_devices(self) -> list[InputDevice]:
        reply = self.request({"cmd": "devices"})
        return [InputDevice(str(d["id"]), str(d.get("name") or d["id"]))
                for d in reply.get("inputs") or ()]

    def mic_test(self, device: str = "", seconds: float = 3.0) -> MicResult:
        reply = self.request({"cmd": "mic-test", "device": device, "seconds": seconds},
                             timeout=seconds + 60.0)
        return MicResult(float(reply.get("peak") or 0.0), float(reply.get("seconds") or 0.0),
                         str(reply.get("text") or ""), str(reply.get("failed") or ""))

    def say(self, sentences: list[str], *, target: str = "default",
            app_name: str = "gamehail-preview", volume: float = 1.0, voice: str = "",
            length_scale: float | None = None, peak: float | None = None) -> SampleResult:
        msg: dict[str, Any] = {"cmd": "say", "sentences": list(sentences), "target": target,
                               "app_name": app_name, "volume": volume, "voice": voice}
        if length_scale is not None:
            msg["length_scale"] = length_scale
        if peak is not None:
            msg["peak"] = peak
        reply = self.request(msg, timeout=120.0)
        return SampleResult(bool(reply.get("played")), bool(reply.get("stopped")))

    def stop_sample(self) -> None:
        self.request({"cmd": "say", "stop": True})

    def prompt(self, game: str = "", advanced: dict[str, Any] | None = None) -> PromptView:
        return PromptView.from_reply(self.request(self._draft("prompt", game, advanced),
                                                  timeout=15.0))

    def try_question(self, question: str, game: str = "",
                     advanced: dict[str, Any] | None = None) -> Tried:
        # The engine stops when this connection ends, as it does with this process.
        return Tried.from_reply(self.request(
            {**self._draft("try", game, advanced), "question": question}, timeout=75.0))

    def stop_trying(self) -> None:
        self.request({"cmd": "try", "stop": True})

    @staticmethod
    def _draft(cmd: str, game: str, advanced: dict[str, Any] | None) -> dict[str, Any]:
        msg: dict[str, Any] = {"cmd": cmd}
        if game:
            msg["game"] = game
        if advanced:
            msg["advanced"] = advanced
        return msg
