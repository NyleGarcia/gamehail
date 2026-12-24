"""The Python half of parity.rs: run jobs through the real gamehail package.

Reads a JSON list of jobs on stdin, writes a JSON list of results on stdout.
"""

import json
import logging
import os
import sys
from pathlib import Path
from types import SimpleNamespace

from gamehail import gamemodules, names, prewarm
from gamehail.backends.base import ToolCall
from gamehail.backends.claude_cli import reachable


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
        backend=SimpleNamespace(ask=lambda *_: iter(
            [SimpleNamespace(text="yes", final=True, calls=calls)])))
    pipeline.Pipeline.ask(pipe, "q")
    pipeline.log.removeHandler(handler)
    return lines[-1]


JOBS = {"names": run_names, "load": run_load, "pass": run_pass, "reachable": run_reachable,
        "log": run_log}

if __name__ == "__main__":
    json.dump([JOBS[job["kind"]](job) for job in json.load(sys.stdin)], sys.stdout)
