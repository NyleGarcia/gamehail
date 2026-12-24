"""Names the game's MCP server teaches: this build's ores, plants and spoken forms.

A module file is written by hand and goes stale with a patch. When the server has a tool
that lists the current names (`names_tool`, starorg-codex's voice_guide), gamehail reads
it in the background, keeps it on disk, and adds only what the module does not already
say. Without the tool, or before it has answered once, the module stands alone.
"""

from __future__ import annotations

import dataclasses
import json
import logging
import os
import re
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from .gamemodules import GameModule

log = logging.getLogger(__name__)

# These go into the system prompt, so take names only: short, plain, and not many.
_NAME = re.compile(r"[\w][\w '().&/+-]{1,47}")
_MAX = 150


def cache_path(module_id: str) -> Path:
    base = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    return base / "gamehail" / f"names-{module_id}.json"


def load(module_id: str) -> dict[str, Any]:
    try:
        data = json.loads(cache_path(module_id).read_text())
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def parse(result: dict | None) -> dict[str, Any] | None:
    """What gamehail keeps of a tools/call result; None if the server has no such tool."""
    if not result or result.get("isError"):
        return None
    try:
        text = "".join(c.get("text", "") for c in result["content"])
        data = json.loads(text)
        names = data["names"]
        ores = _names(o["name"] if isinstance(o, dict) else o for o in names.get("ores", []))
        plants = _names(names.get("harvestables", []))
        spoken = {s["written"]: s["say"] for s in data.get("spoken", [])
                  if _NAME.fullmatch(s["written"]) and _NAME.fullmatch(s["say"])}
    except (KeyError, TypeError, ValueError, AttributeError) as exc:
        log.warning("the server's name list is not in a form gamehail knows: %r", exc)
        return None
    if not ores:
        return None
    return {"build": str(data.get("build", "")), "ores": ores, "harvestables": plants,
            "spoken": spoken}


def _names(values) -> list[str]:
    return [v for v in values if isinstance(v, str) and _NAME.fullmatch(v)][:_MAX]


def save(module_id: str, data: dict[str, Any]) -> bool:
    """Store it; True if it differs from what was there."""
    if load(module_id) == data:
        return False
    path = cache_path(module_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=1))
    tmp.replace(path)
    return True


def extend(module: GameModule, data: dict[str, Any]) -> GameModule:
    """The module plus the names it does not mention yet."""
    if not data:
        return module
    prompt = module.system_prompt.casefold()

    def new(name: str) -> bool:
        # "Decari Pod" is known when the prompt says "decari".
        words = re.sub(r"\(.*?\)", "", name).casefold().split()
        return not any(re.search(rf"\b{re.escape(w)}", prompt) for w in words if len(w) > 2)

    ores = [n for n in data.get("ores", []) if new(n)]
    plants = [n for n in data.get("harvestables", []) if new(n) and n not in ores]
    extra = ""
    if ores:
        extra += f"\nOres of this build not listed above: {', '.join(ores)}."
    if plants:
        extra += ("\nOther plants and pickups of this build (ask where_found): "
                  f"{', '.join(plants)}.")
    return dataclasses.replace(
        module,
        system_prompt=module.system_prompt + extra,
        # In front: a name nobody has heard is the one Whisper needs help with, and only
        # the front of the list reaches it. Plants stay out; there are far too many.
        vocabulary=[*(o for o in ores if o not in module.vocabulary), *module.vocabulary],
        pronounce={**data.get("spoken", {}), **module.pronounce},
    )
