"""The Python half of parity.rs: run jobs through the real gamehail package.

Reads a JSON list of jobs on stdin, writes a JSON list of results on stdout. A job that
raises gives {"raised": "<type>"}; parity.rs decides whether Rust should have failed too.
"""

import dataclasses
import json
import socket
import sys
from pathlib import Path
from queue import Queue
from types import SimpleNamespace

from gamehail import config, gamemodules
from gamehail.ipc import ControlServer
from gamehail.lab import LabError


def plain(value):
    if isinstance(value, Path):
        return str(value)
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    return value


def run_config(job):
    return plain(dataclasses.asdict(config.load(Path(job["path"]), job["profile"])))


def run_modules(job):
    if job["bundled"]:
        gamemodules.BUNDLED_DIR = Path(job["bundled"])
    gamemodules.user_dir = lambda: Path(job["user"])
    gamemodules.running_processes = lambda: job["processes"]
    modules = gamemodules.discover()
    out = {}
    for game_id, module in modules.items():
        entry = plain(dataclasses.asdict(module))
        path = module.mcp_config_path(Path(job["work"]))
        entry["mcp_path"] = str(path) if path else None
        # As text: key order is part of what is compared.
        entry["mcp_file"] = path.read_text() if path and not module.mcp_config else None
        out[game_id] = entry
    found = gamemodules.resolve(job["default"], job["auto"], job["override"])
    return {"modules": out, "resolved": found.id if found else None}


class Stub:
    """The twin of `Stub` in common/mod.rs."""

    def __init__(self):
        self.speaker = SimpleNamespace(cfg=SimpleNamespace(enabled=True), cancel=lambda: None)
        self.events = Queue()
        self.pinned = False
        self.page = True

    def trigger(self, action, pressed):
        pass

    def ask(self, text, images=None, channels=None):
        pass

    def reset_backend(self):
        pass

    def route_for(self, action):
        return {"ask_broadcast": ["me", "squad"]}.get(action, ["me"])

    def toggle_last_answer(self):
        self.pinned = not self.pinned
        return {"pinned": self.pinned, "has_answer": True,
                "state": "pinned" if self.pinned else "hidden"}

    def open_page(self):
        if not self.page:
            raise LabError("no page for that")
        return {"url": "https://lab.example/x.html", "name": "Thing"}

    def status(self):
        return {
            "state": "» wo ist Müller?", "game": "star-citizen", "game_name": "Star Citizen",
            "busy": False, "recording": False, "muted": not self.speaker.cfg.enabled,
            "profile": "default", "backend": "persistent", "model": "sonnet",
            "question": "q", "answer": "a \"quoted\"\nanswer", "pinned": self.pinned,
            "channels": ["me"], "routes": {"ask_voice": ["me"]},
        }


def run_protocol(job):
    server = ControlServer(Stub(), Path(job["socket"]))
    server.start()
    try:
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(10)
            sock.connect(job["socket"])
            with sock.makefile("rwb") as stream:
                replies = []
                for line in job["lines"]:
                    stream.write(line.encode() + b"\n")
                    stream.flush()
                    # Pairs, so that the order of the keys is compared.
                    replies.append(list(json.loads(stream.readline()).items()))
        return replies
    finally:
        server.close()


def run_deck(job):
    """The deck plugin's own client, unmodified, against the server on GAMEHAIL_SOCKET."""
    sys.path.insert(0, job["plugin"])
    from ghdeck import client

    return [
        client.press("ask_broadcast"), client.release("ask_broadcast"),
        client.ask("eta", route="ask_broadcast"), client.ask("eta", channels=["squad"]),
        client.mute(True), client.status(), client.mute(False),
        client.show_last(), client.show_last(), client.open_page(), client.cancel(),
    ]


RUN = {"config": run_config, "modules": run_modules, "protocol": run_protocol,
       "deck": run_deck}

results = []
for job in json.load(sys.stdin):
    try:
        results.append(RUN[job["kind"]](job))
    except Exception as exc:  # noqa: BLE001 - failing is a result here
        results.append({"raised": f"{type(exc).__name__}: {exc}"})
json.dump(results, sys.stdout)
