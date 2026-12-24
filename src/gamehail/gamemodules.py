"""Game modules: one file per game, describing how to help with it.

A module is data, not code - a TOML file naming the MCP servers that know the game, the
words the speech recogniser has never met, and how the assistant should answer. Adding a
game means adding a file, and the modules that ship with gamehail are found the same way
as the ones you write.

Search order (later wins on the same id):

1. `src/gamehail/games/*.toml` - shipped with gamehail
2. `~/.config/gamehail/games/*.toml` - yours

Detection is by running process, so switching games switches the assistant with no
keypress. `[games] auto_switch = false` pins whatever `default` names instead.
"""

from __future__ import annotations

import json
import logging
import os
import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

log = logging.getLogger(__name__)

BUNDLED_DIR = Path(__file__).resolve().parent / "games"


def user_dir() -> Path:
    base = os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")
    return Path(base) / "gamehail" / "games"


@dataclass
class GameModule:
    id: str
    name: str
    # Substrings matched against running process names; first hit wins.
    detect: list[str] = field(default_factory=list)
    system_prompt: str = ""
    allowed_tools: list[str] = field(default_factory=list)
    # Words Whisper has never met. Two sources feed the one list actually used:
    # `vocabulary` (or `vocabulary_static`) is gamedata - hand-picked, ships in the repo,
    # works with no network and no API key. `vocabulary_generated` is filled by a
    # scripts/vocab/<id>.py builder that hits the game's own API (UEX/SCW for Star
    # Citizen) when one is reachable; when it is not, whatever was last generated stays
    # in the file, so gamedata is always the fallback - there is no runtime dependency
    # on the API being up.
    vocabulary: list[str] = field(default_factory=list)
    # Written form -> spoken form, for names a voice would mangle ("aUEC").
    pronounce: dict[str, str] = field(default_factory=dict)
    # [tool, arguments] calls that make the MCP server read its slow data early.
    prewarm: list[list[Any]] = field(default_factory=list)
    # MCP tool that lists the current build's names, see names.py.
    names_tool: str = ""
    mcp: dict[str, Any] = field(default_factory=dict)
    mcp_config: Path | None = None  # an existing mcp.json, instead of inline [mcp.*]
    mcp_fallback: Path | None = None  # an mcp.json used while mcp_config's server is down
    model: str | None = None
    effort: str | None = None
    # Site whose pages the Open Lab Page key opens (https), for a game `lab.py` knows.
    lab: str = ""
    source: Path | None = None

    @classmethod
    def from_toml(cls, path: Path) -> "GameModule":
        return cls.from_data(tomllib.loads(path.read_text()), source=path)

    @classmethod
    def from_data(cls, data: dict[str, Any], source: Path | None = None) -> "GameModule":
        game = data.get("game", data)
        mcp_config = game.get("mcp_config")
        fallback = game.get("mcp_fallback")
        # Order preserved, duplicates dropped: a term in both stays where gamedata put
        # it, so a hand-picked entry's position (and any comment above it) is stable
        # across regenerations of the generated half.
        seen: dict[str, None] = {}
        for term in (*game.get("vocabulary", []), *game.get("vocabulary_static", []),
                    *game.get("vocabulary_generated", [])):
            seen.setdefault(term, None)
        stem = source.stem if source else None
        return cls(
            id=game.get("id") or stem,
            name=game.get("name") or stem,
            detect=list(game.get("detect", [])),
            system_prompt=game.get("system_prompt", ""),
            allowed_tools=list(game.get("allowed_tools", [])),
            vocabulary=list(seen),
            pronounce=dict(game.get("pronounce", {})),
            prewarm=[list(c) for c in game.get("prewarm", [])],
            names_tool=game.get("names_tool", ""),
            mcp=data.get("mcp", {}),
            mcp_config=Path(os.path.expandvars(mcp_config)).expanduser() if mcp_config else None,
            mcp_fallback=Path(os.path.expandvars(fallback)).expanduser() if fallback else None,
            model=game.get("model"),
            effort=game.get("effort"),
            lab=game.get("lab", ""),
            source=source,
        )

    def mcp_config_path(self, work_dir: Path) -> Path | None:
        """Where the `claude` CLI should read this module's MCP servers from.

        Inline `[mcp.*]` tables are written out as a real mcp.json, so a module stays a
        single self-contained file while the CLI still gets the format it expects.
        """
        if self.mcp_config:
            return self.mcp_config
        if not self.mcp:
            return None
        servers = {}
        for name, entry in self.mcp.items():
            server = dict(entry)
            for key in ("command", "url"):
                if key in server:
                    server[key] = os.path.expandvars(str(server[key]))
            if "args" in server:
                server["args"] = [os.path.expandvars(str(a)) for a in server["args"]]
            servers[name] = server
        work_dir.mkdir(parents=True, exist_ok=True)
        out = work_dir / f"mcp-{self.id}.json"
        out.write_text(json.dumps({"mcpServers": servers}, indent=2))
        return out


def _load_raw(directory: Path) -> dict[str, tuple[Path, dict[str, Any]]]:
    """Parsed TOML for every module file in a directory, keyed by game id."""
    found: dict[str, tuple[Path, dict[str, Any]]] = {}
    if not directory.is_dir():
        return found
    for path in sorted(directory.glob("*.toml")):
        try:
            data = tomllib.loads(path.read_text())
        except (OSError, tomllib.TOMLDecodeError) as exc:
            log.error("ignoring game module %s: %s", path, exc)
            continue
        game_id = data.get("game", data).get("id") or path.stem
        found[game_id] = (path, data)
    return found


def _merge_module_data(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    """A user module adds to and overrides a bundled one of the same id - it does not
    replace it. Without this, adding just an [mcp.*] block in the user file would
    silently drop the bundled system_prompt and vocabulary, defeating the reason
    vocabulary_static exists (surviving an update) the moment MCP config moves out of
    the bundled file and into the user's.
    """
    merged = dict(base)
    base_game, override_game = base.get("game", {}), override.get("game", {})
    if base_game or override_game:
        merged["game"] = {**base_game, **override_game}
    base_mcp, override_mcp = base.get("mcp", {}), override.get("mcp", {})
    if base_mcp or override_mcp:
        # Per-server, not whole-table: a user adding [mcp.scmcp] must not remove a
        # bundled [mcp.other_server] the same module also declared.
        merged["mcp"] = {**base_mcp, **override_mcp}
    for key in ("mcp_config",):
        if key in override:
            merged[key] = override[key]
    return merged


def discover() -> dict[str, GameModule]:
    bundled = _load_raw(BUNDLED_DIR)
    user = _load_raw(user_dir())

    modules: dict[str, GameModule] = {}
    for game_id in {*bundled, *user}:
        if game_id in bundled and game_id in user:
            path, data = user[game_id][0], _merge_module_data(bundled[game_id][1], user[game_id][1])
        elif game_id in user:
            path, data = user[game_id]
        else:
            path, data = bundled[game_id]
        try:
            modules[game_id] = GameModule.from_data(data, source=path)
        except TypeError as exc:
            log.error("ignoring game module %s: %s", path, exc)
    return modules


def running_processes() -> list[str]:
    names = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            names.append((entry / "comm").read_text().strip())
        except OSError:
            continue  # the process ended between listing and reading
    return names


def detect(modules: dict[str, GameModule] | None = None,
           processes: list[str] | None = None) -> GameModule | None:
    """The module whose game is running, if any."""
    modules = discover() if modules is None else modules
    processes = running_processes() if processes is None else processes
    lowered = [p.lower() for p in processes]
    for module in modules.values():
        for needle in module.detect:
            needle = needle.lower()
            if any(needle in name for name in lowered):
                return module
    return None


def resolve(default_id: str = "generic", auto_switch: bool = True,
            override: str | None = None) -> GameModule | None:
    """Which module to answer as: an explicit choice, then detection, then the default."""
    modules = discover()
    if override:
        if override in modules:
            return modules[override]
        log.error("unknown game module %r; known: %s", override, sorted(modules))
    if auto_switch and (found := detect(modules)):
        return found
    return modules.get(default_id)
