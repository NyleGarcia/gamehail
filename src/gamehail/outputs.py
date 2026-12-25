"""Which audio channels other people can hear. No Qt, no audio: both the settings window and
the pipeline ask, and `rust/crates/gamehaild/src/advanced.rs` is the same rule in Rust.
"""

from __future__ import annotations

import subprocess

CHAT_SINK = "openwave_chat_mix"  # what OpenWave hands to the voice app


def _pactl(*args: str) -> str:
    try:
        return subprocess.run(["pactl", *args], capture_output=True, text=True,
                              timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return ""


def default_sink() -> str:
    return _pactl("get-default-sink").strip()


def sink_names() -> dict[str, str]:
    names = [line.split("\t")[1] for line in _pactl("list", "short", "sinks").splitlines()
             if "\t" in line]
    return {name: name for name in names}


def split_outputs(channels: list[dict], routes: dict[str, list[str]], default: str,
                  sinks: dict[str, str], player: str) -> tuple[list[dict], list[dict], set[str]]:
    """The user's own channels, the ones made for others, and the sinks others hear.

    A channel is taken to be heard by others if it plays on the chat mix, is the squad's, or
    is only used when asking for the squad; whatever else shares its output is out too.
    """
    def sink(channel: dict) -> str:
        target = channel["target"]
        # pw-play moves to the default output when the target is not there.
        if player == "aplay" or target == "default" or (sinks and target not in sinks):
            return default
        return target

    alone, squad = routes.get("ask_voice", []), routes.get("ask_broadcast", [])
    shared = [c for c in channels
              if sink(c) == CHAT_SINK or c["name"] == "squad"
              or (c["name"] in squad and c["name"] not in alone)]
    heard = {CHAT_SINK, *(sink(c) for c in shared)}
    own = [c for c in channels if c not in shared and sink(c) not in heard]
    return own, shared, heard


def heard_by_others(name: str, channels: list[dict], routes: dict[str, list[str]],
                    default: str, sinks: dict[str, str], player: str = "pw-play") -> bool:
    """Whether what the channel `name` plays may reach voice chat."""
    own, _shared, _heard = split_outputs(channels, routes, default, sinks, player)
    return name not in {c["name"] for c in own}


def shared_channels(tts) -> list[str]:
    """The names of the channels in a `TtsConfig` that others can hear, as things are now."""
    channels = [{"name": c.name, "target": c.target} for c in tts.channels]
    own, _shared, _heard = split_outputs(channels, tts.routes, default_sink(), sink_names(),
                                         tts.player)
    own_names = {c["name"] for c in own}
    return [c["name"] for c in channels if c["name"] not in own_names]


def others_hear(tts, route: list[str], look: bool = True) -> bool:
    """Whether an answer on these channels is heard by anyone but the player. A channel that
    is switched off is not. Without `look` the desktop is not asked where "default" leads."""
    enabled = [c.name for c in tts.channels if c.enabled and c.name in route]
    if not enabled:
        return False
    channels = [{"name": c.name, "target": c.target} for c in tts.channels]
    where = (default_sink(), sink_names()) if look else ("", {})
    return any(heard_by_others(name, channels, tts.routes, *where, tts.player)
               for name in enabled)
