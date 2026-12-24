"""Have a game's MCP server read its slow data before the pilot asks for it.

starorg-codex extracts datasets from the game's archive the first time a tool needs
them, 10-30 s each, and keeps them on disk until the archive changes. Launching Star
Citizen touches the archive, so every launch made the first question of each kind wait -
72 s for "where can I buy a P8-AR" (four datasets in a row).

A module lists cheap calls that between them touch every dataset (`prewarm`). They run
in a separate, short-lived server process when the daemon starts and again whenever the
game appears; once the cache is warm a full pass takes a second or two.
"""

from __future__ import annotations

import json
import logging
import os
import queue
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from . import gamemodules, names

log = logging.getLogger(__name__)

CALL_TIMEOUT_S = 180.0
POLL_S = 20.0
SETTLE_S = 30.0


def stdio_server(config: Path | None) -> dict[str, Any] | None:
    """The first server started by command. A hosted one keeps its own cache warm."""
    try:
        servers = json.loads(config.read_text())["mcpServers"] if config else {}
    except (OSError, ValueError, KeyError) as exc:
        log.warning("prewarm: cannot read %s: %s", config, exc)
        return None
    return next((s for s in servers.values() if s.get("command")), None)


def run(server: dict[str, Any], calls: list[list], stop: threading.Event,
        results: list[dict | None] | None = None) -> int:
    """Make the calls in order; returns how many were answered.

    `results`, if given, collects each answer's `result` (None for an error reply).
    """
    proc = subprocess.Popen(
        [server["command"], *server.get("args", [])],
        env={**os.environ, **server.get("env", {})},
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        # Below the game, but not idle-only: the pilot may be about to ask.
        preexec_fn=lambda: os.nice(10),
    )
    replies: queue.Queue[dict | None] = queue.Queue()

    def pump() -> None:
        for line in proc.stdout:  # type: ignore[union-attr]
            try:
                replies.put(json.loads(line))
            except ValueError:
                continue
        replies.put(None)

    threading.Thread(target=pump, name="prewarm-read", daemon=True).start()

    def send(method: str, params: dict | None = None, ident: int | None = None) -> bool:
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        if ident is not None:
            message["id"] = ident
        proc.stdin.write(json.dumps(message) + "\n")  # type: ignore[union-attr]
        proc.stdin.flush()  # type: ignore[union-attr]
        deadline = time.monotonic() + CALL_TIMEOUT_S
        while ident is not None:
            if stop.is_set() or time.monotonic() > deadline:
                return False
            try:
                reply = replies.get(timeout=0.25)
            except queue.Empty:
                continue
            if reply is None:
                return False
            if reply.get("id") == ident:
                if results is not None and method == "tools/call":
                    results.append(reply.get("result"))
                return True
        return True

    answered = 0
    try:
        if not send("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                   "clientInfo": {"name": "gamehail-prewarm", "version": "1"}}, 1):
            return 0
        send("notifications/initialized")
        for number, (tool, arguments) in enumerate(calls, start=2):
            started = time.monotonic()
            if not send("tools/call", {"name": tool, "arguments": arguments}, number):
                break
            answered += 1
            if (took := time.monotonic() - started) > 2:
                log.info("prewarm: %s read game data in %.0fs", tool, took)
    except (OSError, ValueError) as exc:
        log.warning("prewarm stopped: %s", exc)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    return answered


class Prewarmer:
    """Runs the active module's calls at startup and each time its game appears."""

    def __init__(self, pipeline):
        self._pipeline = pipeline
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._loop, name="prewarm", daemon=True)

    def start(self) -> None:
        self._thread.start()

    def close(self) -> None:
        self._stop.set()
        if self._thread.is_alive():
            self._thread.join(timeout=6)

    def _loop(self) -> None:
        warmed_id, seen = None, set()
        while not self._stop.is_set():
            module = self._pipeline.module
            if module and module.prewarm:
                # By process, not "is the game detected": the launcher counts as the game
                # too, and is usually open long before the game itself starts.
                running = self._running(module)
                started = running - seen
                if module.id != warmed_id or started:
                    if warmed_id is not None and started:
                        # The archive is touched while the game starts; let that settle.
                        self._stop.wait(SETTLE_S)
                    self._warm(module)
                    warmed_id = module.id
                seen = running
            self._stop.wait(POLL_S)

    @staticmethod
    def _running(module) -> set[str]:
        names = [n.lower() for n in gamemodules.running_processes()]
        return {d for d in module.detect if any(d.lower() in n for n in names)}

    def _warm(self, module) -> None:
        server = stdio_server(self._pipeline.cfg.backend.mcp_config)
        if server is None:
            return
        started = time.monotonic()
        try:
            done = run(server, module.prewarm, self._stop)
        except OSError as exc:
            log.warning("prewarm could not start the server: %s", exc)
            return
        log.info("prewarm: %d of %d %s lookups ready in %.0fs", done, len(module.prewarm),
                 module.name, time.monotonic() - started)
        if module.names_tool:
            self._learn_names(server, module)

    def _learn_names(self, server: dict[str, Any], module) -> None:
        answers: list[dict | None] = []
        try:
            run(server, [[module.names_tool, {}]], self._stop, answers)
        except OSError:
            return
        learned = names.parse(answers[0]) if answers else None
        if learned is None:
            log.debug("the server has no %s; using the module's own names", module.names_tool)
        elif names.save(module.id, learned):
            log.info("learned %d ores and %d plants and pickups of build %s", len(learned["ores"]),
                     len(learned["harvestables"]), learned["build"])
            self._pipeline.names_learned(module.id)
