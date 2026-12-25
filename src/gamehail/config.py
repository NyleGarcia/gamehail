"""TOML config loading with per-game profiles."""

from __future__ import annotations

import logging
import os
import tomllib
from copy import deepcopy
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any

log = logging.getLogger(__name__)

DEFAULT_CONFIG_PATH = Path(
    os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")
) / "gamehail" / "config.toml"


def _expand(p: str | None) -> Path | None:
    return Path(p).expanduser() if p else None


@dataclass
class BackendConfig:
    mode: str = "persistent"  # "persistent" | "oneshot"
    model: str = "sonnet"
    mcp_config: Path | None = None
    # Used instead of mcp_config while its hosted server cannot be reached. It should give
    # the server the same name, so the prompt and allowed_tools fit both.
    mcp_fallback: Path | None = None
    system_prompt: str = (
        "You are a live in-game assistant. The user is playing and cannot read long text. "
        "Answer in at most 3 short sentences, numbers first, no preamble, no markdown. "
        "Use the game MCP tools for any factual lookup instead of guessing."
    )
    allowed_tools: list[str] = field(default_factory=lambda: ["Read"])
    permission_mode: str = "dontAsk"
    restricted: bool = True
    effort: str | None = "low"
    add_dirs: list[Path] = field(default_factory=list)
    timeout_s: float = 120.0
    # Restart the persistent session after this many turns. Bounds context growth, but
    # also matters for behaviour: a long-lived session's own prior turns bleed into
    # later ones (a run of "nothing found" answers made the model give up faster on the
    # next question, even with an explicit instruction not to - confirmed by resetting
    # mid-session and getting the right answer immediately after). Kept low now that a
    # reset's cost is mostly hidden - see Pipeline.reset_backend().
    max_turns: int = 15
    # Not settings: filled in here and by the pipeline.
    cwd: Path | None = None  # where the child runs, which is a folder its Read may open
    notes: Path | None = None  # the player's notes, opened through notes.py


@dataclass
class HotkeyConfig:
    # Off by default: the deck plugin and the control socket cover triggering without
    # needing membership of the `input` group, and without risking a key the game owns.
    # Turn this on to read /dev/input directly for hold-to-talk on a key or HOTAS button.
    enabled: bool = False
    # Held = push-to-talk. Tapped = screenshot question (voice follows if held).
    ask_voice: str = "KEY_F13"
    ask_screen: str = "KEY_F14"
    ask_broadcast: str = "KEY_F16"
    cancel: str = "KEY_F15"
    devices: list[str] = field(default_factory=list)  # empty = autodetect
    min_hold_ms: int = 150


@dataclass
class SttConfig:
    input_device: str = ""  # PortAudio device name (empty = system default)
    model: str = "small.en"
    device: str = "auto"  # auto | cuda | cpu
    compute_type: str = "auto"
    language: str = "en"
    samplerate: int = 16000
    max_seconds: float = 30.0
    # Words Whisper has never met - ship names, commodities, systems. Passed as the
    # decoder's initial prompt, which biases it towards spelling them the game's way
    # instead of the nearest English phrase ("lara night" for laranite).
    vocabulary: list[str] = field(default_factory=list)


@dataclass
class TtsChannel:
    """One audio destination for spoken answers.

    `target` is a PipeWire sink node name ("default" for whatever you are listening
    to); `app_name` is the application.name the stream carries, which is what
    OpenWave binds an app source row to.
    """

    name: str = "me"
    target: str = "default"
    app_name: str = "gamehail"
    volume: float = 1.0
    voice_model: Path | None = None  # overrides TtsConfig.voice_model
    enabled: bool = True


def _default_channels() -> list[TtsChannel]:
    return [
        TtsChannel(name="me", target="default", app_name="gamehail"),
        TtsChannel(
            name="squad", target="openwave_chat_mix", app_name="gamehail-squad",
            enabled=False,
        ),
    ]


def _default_routes() -> dict[str, list[str]]:
    return {
        "ask_voice": ["me"],
        "ask_screen": ["me"],
        "ask_broadcast": ["me", "squad"],
    }


@dataclass
class TtsConfig:
    enabled: bool = True
    # A piper .onnx or a Kokoro .kokoro in the voices directory (per-channel overridable)
    voice_model: Path | None = None
    # piper voice used when Kokoro fails; unset = the first piper voice installed
    fallback_voice: Path | None = None
    kokoro_model: str = "int8"  # "int8" (light) | "full" (325 MB, a little slower)
    kokoro_threads: int = 4  # CPU cores a sentence may use; 2 is ~0.15s slower
    # Written form -> how to say it. Set from the game module, not by hand.
    pronounce: dict[str, str] = field(default_factory=dict)
    speaker: int | None = None
    length_scale: float | None = None
    player: str = "pw-play"  # "pw-play" (routable) or "aplay" (default sink only)
    # Ceiling applied to every sentence before playback. piper renders at full scale,
    # which clips against game audio already in the mix.
    peak: float = 0.5
    channels: list[TtsChannel] = field(default_factory=_default_channels)
    routes: dict[str, list[str]] = field(default_factory=_default_routes)


@dataclass
class ScreenConfig:
    enabled: bool = True
    mode: str = "active"  # active | full
    max_width: int = 1280
    quality: int = 4  # ffmpeg -q:v, lower is better quality


@dataclass
class OverlayConfig:
    enabled: bool = True
    width: int = 620
    corner: str = "top-right"  # top-right | top-left | bottom-right | bottom-left
    margin: int = 24
    font_size: int = 15
    opacity: float = 0.92
    hide_after_s: float = 20.0
    card: bool = True  # the info card with an answer (gamehaild only, see docs/cards.md)
    card_place: str = "under"  # under (the answer box) | own (dragged by itself)


@dataclass
class GamesConfig:
    """Which game module answers. Modules live in `gamemodules.py`."""

    auto_switch: bool = True   # follow whichever game is running
    default: str = "generic"   # when nothing is detected
    override: str = ""         # pin one module regardless of what is running


@dataclass
class UiConfig:
    tray: bool = True
    show_answers_in_tray: bool = True


@dataclass
class ObsConfig:
    """Pages for OBS, served by gamehaild (docs/cards.md). Nothing here acts on it; the
    settings window writes it. The address in use is `Status.obs`."""

    enabled: bool = False
    port: int = 47811
    squad_only: bool = False  # only answers that were also spoken to the squad


@dataclass
class LabConfig:
    """How Open Lab Page opens its window (see `lab.py`)."""

    # Command line for the page; the link replaces "{url}" or goes last. Empty = a small
    # app window of an installed Chromium-family browser, else xdg-open.
    command: str = ""
    width: int = 820  # size of that default window
    height: int = 900


@dataclass
class Config:
    path: Path | None = None
    profile: str = "default"
    backend: BackendConfig = field(default_factory=BackendConfig)
    hotkeys: HotkeyConfig = field(default_factory=HotkeyConfig)
    stt: SttConfig = field(default_factory=SttConfig)
    tts: TtsConfig = field(default_factory=TtsConfig)
    screen: ScreenConfig = field(default_factory=ScreenConfig)
    overlay: OverlayConfig = field(default_factory=OverlayConfig)
    ui: UiConfig = field(default_factory=UiConfig)
    obs: ObsConfig = field(default_factory=ObsConfig)
    games: GamesConfig = field(default_factory=GamesConfig)
    lab: LabConfig = field(default_factory=LabConfig)
    # Game id -> the player's additions, as written: `advanced.Advanced.parse` reads them.
    # The settings window edits these, so nothing is cut or cleaned here.
    advanced: dict[str, dict[str, Any]] = field(default_factory=dict)
    work_dir: Path = Path("/tmp/gamehail")


_DERIVED = {"cwd", "notes"}  # of BackendConfig


def _merge(base: Any, patch: dict[str, Any]) -> Any:
    """Return a copy of a dataclass with keys from `patch` applied."""
    known = {f.name for f in base.__dataclass_fields__.values()}
    if isinstance(base, BackendConfig):
        known -= _DERIVED
    unknown = set(patch) - known
    if unknown:
        raise ValueError(f"unknown keys for {type(base).__name__}: {sorted(unknown)}")
    return replace(base, **patch)


def _coerce(section: str, data: dict[str, Any]) -> dict[str, Any]:
    out = dict(data)
    if section == "backend":
        if "mcp_config" in out:
            out["mcp_config"] = _expand(out["mcp_config"])
        if "mcp_fallback" in out:
            out["mcp_fallback"] = _expand(out["mcp_fallback"])
        if "add_dirs" in out:
            out["add_dirs"] = [Path(p).expanduser() for p in out["add_dirs"]]
    if section == "tts":
        if "voice_model" in out:
            out["voice_model"] = _expand(out["voice_model"])
        if "fallback_voice" in out:
            out["fallback_voice"] = _expand(out["fallback_voice"])
        if "channels" in out:
            out["channels"] = [
                TtsChannel(**{**ch, "voice_model": _expand(ch.get("voice_model"))})
                for ch in out["channels"]
            ]
        if "routes" in out:
            out["routes"] = {k: list(v) for k, v in out["routes"].items()}
    return out


def local_path_for(path: Path) -> Path:
    """UI-managed settings live beside the config as `<name>.local.toml`.

    Writing them separately keeps the hand-written file - and its comments - intact,
    since a TOML round-trip through a writer would drop every comment in it.
    """
    return path.with_name(f"{path.stem}.local{path.suffix}")


def _profile_layer(raw: dict[str, Any], profile: str) -> dict[str, Any]:
    table = raw.get("profiles", {})
    if isinstance(table, dict) and isinstance(table.get(profile), dict):
        return table[profile]
    return {}


def _add_advanced(advanced: dict[str, dict[str, Any]], layer: dict[str, Any]) -> None:
    """Key by key within a game, as in a section. A table (`mishears`) is one value: with
    parts of it merged, an entry deleted in the settings window would come back."""
    games = layer.get("advanced", {})
    if not isinstance(games, dict):
        log.warning("config: [advanced] is not a table, ignored")
        return
    for game, table in games.items():
        if isinstance(table, dict):
            advanced.setdefault(game, {}).update(table)
        else:
            log.warning("config: advanced.%s is not a table, ignored", game)


def load(path: Path | None = None, profile: str | None = None) -> Config:
    path = path or DEFAULT_CONFIG_PATH
    raw: dict[str, Any] = {}
    if path.is_file():
        raw = tomllib.loads(path.read_text())

    local_path = local_path_for(path)
    local: dict[str, Any] = {}
    if local_path.is_file():
        local = tomllib.loads(local_path.read_text())

    profile = profile or local.get("profile") or raw.get("profile") or "default"
    # Later layers win: file, its profile, then the UI-managed overlay and its profile.
    layers = [
        raw,
        _profile_layer(raw, profile),
        local,
        _profile_layer(local, profile),
    ]

    cfg = Config(path=path, profile=profile)
    for layer in layers:
        for section in ("backend", "hotkeys", "stt", "tts", "screen", "overlay", "ui",
                        "games", "lab", "obs"):
            if section in layer:
                setattr(cfg, section, _merge(getattr(cfg, section), _coerce(section, layer[section])))
        _add_advanced(cfg.advanced, layer)
        if "work_dir" in layer:
            cfg.work_dir = Path(layer["work_dir"]).expanduser()

    cfg.work_dir.mkdir(parents=True, exist_ok=True)
    if cfg.work_dir not in cfg.backend.add_dirs:
        cfg.backend.add_dirs.append(cfg.work_dir)
    cfg.backend.cwd = cfg.work_dir
    return cfg


# -- writing back ----------------------------------------------------------------


def _deep_merge(base: dict[str, Any], patch: dict[str, Any]) -> dict[str, Any]:
    out = deepcopy(base)
    for key, value in patch.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _deep_merge(out[key], value)
        else:
            out[key] = value
    return out


def save_patch(patch: dict[str, Any], path: Path | None = None) -> Path:
    """Merge `patch` into the UI-managed overlay file, leaving the main config alone.

    The overlay is loaded after the main file and after its profile table, so what the
    settings window writes is what takes effect. The tables of an advanced setting are
    replaced, not merged, or no entry could ever be deleted.
    """
    import tomli_w

    path = local_path_for(path or DEFAULT_CONFIG_PATH)
    path.parent.mkdir(parents=True, exist_ok=True)
    current = tomllib.loads(path.read_text()) if path.is_file() else {}
    merged = _deep_merge(current, patch)
    for game, table in patch.get("advanced", {}).items():
        before = current.get("advanced")
        before = before.get(game) if isinstance(before, dict) else None
        merged["advanced"][game] = {**(before if isinstance(before, dict) else {}), **table}
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(tomli_w.dumps(merged))
    tmp.replace(path)
    return path
