"""The Python half of parity.rs: run jobs through the real gamehail package.

Reads a JSON list of jobs on stdin, writes a JSON list of results on stdout.
"""

import json
import logging
import os
import sys
from pathlib import Path
from types import SimpleNamespace

from gamehail import advanced, gamemodules, names, notes, prewarm
from gamehail.backends.base import ToolCall
from gamehail.backends.claude_cli import reachable
from gamehail.config import BackendConfig


def shipped(game_id):
    gamemodules.user_dir = lambda: Path("/nonexistent")
    return gamemodules.discover()[game_id]


def run_names(job):
    """A tool's answer: what is kept of it, the cache file, and the module it extends."""
    module = (gamemodules.GameModule.from_data(job["module"]) if isinstance(job["module"], dict)
              else shipped(job["module"]))
    os.environ["XDG_CACHE_HOME"] = job["cache"]
    kept = names.parse(job["answer"])
    if kept is None:
        return {"kept": None}
    assert names.save(module.id, kept)
    taught = names.extend(module, names.load(module.id))
    return {"kept": kept, "file": names.cache_path(module.id).read_text(),
            "prompt": taught.system_prompt, "vocabulary": taught.vocabulary,
            "pronounce": taught.pronounce}


def run_load(job):
    os.environ["XDG_CACHE_HOME"] = job["cache"]
    return names.load(job["id"])


def run_pass(job):
    os.environ["XDG_CACHE_HOME"] = job["cache"]
    config = {k: Path(job[k]) if job[k] else None for k in ("mcp_config", "mcp_fallback")}
    pipe = SimpleNamespace(
        cfg=SimpleNamespace(backend=SimpleNamespace(allowed_tools=job["allowed"], **config)),
        names_learned=lambda _id: None)
    module = gamemodules.GameModule.from_data(job["module"])
    prewarm.Prewarmer(pipe)._warm(module)
    return names.load(module.id)


def run_reachable(job):
    return reachable(Path(job["config"]), job["timeout"])


def run_log(job):
    """The `from:` line of a turn that made these lookups."""
    from gamehail import pipeline

    lines = []
    handler = logging.Handler()
    handler.emit = lambda record: lines.append(record.getMessage())
    pipeline.log.addHandler(handler)
    pipeline.log.setLevel(logging.INFO)
    calls = tuple(ToolCall(name, args, "") for name, args in job["calls"])
    nothing = lambda *_: None  # noqa: E731
    pipe = SimpleNamespace(
        refresh_module=nothing, route_for=lambda _: ["me"], _emit=nothing,
        speaker=SimpleNamespace(begin=nothing, feed=nothing, flush=nothing),
        _answer=lambda *_: iter([SimpleNamespace(text="yes", final=True, calls=calls)]))
    pipeline.Pipeline.ask(pipe, "q")
    pipeline.log.removeHandler(handler)
    return lines[-1]


def run_advanced(job):
    """A game's table on top of a module and what its server taught."""
    module = (gamemodules.GameModule.from_data(job["module"]) if isinstance(job["module"], dict)
              else shipped(job["module"]))
    parsed = advanced.Advanced.parse(job["raw"])
    listing = notes.scan(parsed.knowledge_dir) if parsed.knowledge_dir else None
    own = BackendConfig(system_prompt=" own ", effort="high", restricted=False,
                        cwd=Path(job["dirs"][0]), add_dirs=[Path(d) for d in job["dirs"]])
    setup = advanced.set_up(own, module,
                            names.parse(job["answer"]) or {}, parsed, listing, Path("/x.json"))

    def backend(cfg):
        return [cfg.system_prompt, cfg.allowed_tools, cfg.model, cfg.effort,
                str(cfg.mcp_config), str(cfg.notes) if cfg.notes else None,
                [str(d) for d in cfg.add_dirs], cfg.restricted]
    return {"problems": parsed.problems, "for_squad": parsed.knowledge_for_squad,
            "private": parsed.knowledge_is_private,
            "parts": [{"from": s, "text": t} for s, t in setup.parts],
            "vocabulary": setup.vocabulary, "pronounce": setup.pronounce,
            "backend": backend(setup.backend), "public": backend(setup.public),
            "heard": [parsed.correct(h) for h in job["heard"]],
            "news": advanced.notes_changed("q?", listing or notes.Listing())}


def run_scan(job):
    listing = notes.scan(job["folder"])
    return {"files": listing.files, "problems": listing.problems, "text": listing.text()}


JOBS = {"advanced": run_advanced, "scan": run_scan,
        "names": run_names, "load": run_load, "pass": run_pass, "reachable": run_reachable,
        "log": run_log}

if __name__ == "__main__":
    json.dump([JOBS[job["kind"]](job) for job in json.load(sys.stdin)], sys.stdout)
