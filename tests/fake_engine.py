"""An engine for tests: the control socket of `gamehaild`, without the engine.

Every line it sends is written out here as in "Phase 2 contract" of
docs/plans/specs/rust-port.md, and a command with a field that is not in the contract fails
the test through `complaints`. Run as a script it serves until killed:

    python tests/fake_engine.py /path/to.sock
"""

from __future__ import annotations

import json
import os
import socket
import sys
import threading
import time
from pathlib import Path

EXTRAS = ("key", "level", "changed", "card")
FIELDS = {  # command -> the fields the contract gives it
    "press": {"action"}, "release": {"action"}, "ask": {"text", "route", "channels"},
    "cancel": {"speech_only"}, "reset": set(), "mute": {"on"}, "move-overlay": set(),
    "show-last": set(), "open-page": set(), "status": set(), "subscribe": {"ui", "events"},
    "reload": set(), "quit": set(), "devices": set(), "mic-test": {"device", "seconds"},
    "unpin": set(),
    "say": {"sentences", "target", "app_name", "volume", "voice", "length_scale", "peak",
            "stop"},
}


class FakeEngine:
    def __init__(self, path: Path | str, **status):
        self.path = Path(path)
        self.state = {
            "state": "idle", "game": "star-citizen", "game_name": "Star Citizen",
            "busy": False, "recording": False, "muted": False, "profile": "default",
            "backend": "persistent", "model": "sonnet", "question": "", "answer": "",
            "pinned": False, "channels": ["me"], "routes": {"ask_voice": ["me"]},
            "key_held": False, "engine": "gamehaild", "protocol": 2, "config": "", **status}
        self.replies: dict[str, dict] = {}  # command -> a reply to give instead
        self.seen: list[dict] = []  # every command but `status`, in order
        self.asked = 0  # how many times `status` was
        self.complaints: list[str] = []
        self.restart: list[str] = []
        self.frozen = threading.Event()  # set: connections are accepted, nothing is said
        self._sample: tuple[threading.Event, list[bool]] | None = None
        self._streams: list[tuple[socket.socket, set[str], str]] = []
        self._conns: list[socket.socket] = []
        self._lock = threading.Lock()
        self._listener: socket.socket | None = None

    # -- lifetime ----------------------------------------------------------
    def start(self) -> FakeEngine:
        self.path.unlink(missing_ok=True)
        self._listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._listener.bind(str(self.path))
        self._listener.listen(16)
        threading.Thread(target=self._accept, args=(self._listener,), daemon=True).start()
        return self

    def stop(self) -> None:
        """Go away as a killed process does: every connection ends, the socket is gone."""
        with self._lock:
            listener, self._listener = self._listener, None
            conns, self._conns, self._streams = self._conns, [], []
        if listener is None:
            return
        self.finish(stopped=True)
        self.path.unlink(missing_ok=True)
        for sock in (listener, *conns):
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        listener.close()

    def finish(self, stopped: bool = False) -> None:
        """The sample that is playing ends."""
        with self._lock:
            sample, self._sample = self._sample, None
        if sample is not None:
            sample[1].append(stopped)
            sample[0].set()

    # -- events ------------------------------------------------------------
    def emit(self, kind: str, payload: str = "") -> None:
        if kind == "status":
            self.state["state"] = payload
        elif kind == "hide" or (kind == "answer" and payload):
            self.state["state"] = "idle"
        elif kind == "key":
            self.state["key_held"] = payload == "down"
        with self._lock:
            streams = list(self._streams)
        for conn, extras, _ui in streams:
            if kind not in EXTRAS or kind in extras:
                self._send(conn, {"kind": kind, "payload": payload})

    @property
    def surfaces(self) -> list[str]:
        return [ui for _conn, _extras, ui in self._streams]

    def commands(self) -> list[str]:
        return [msg["cmd"] for msg in self.seen if msg["cmd"] != "subscribe"]

    # -- the socket --------------------------------------------------------
    def _accept(self, listener: socket.socket) -> None:
        while True:
            try:
                conn, _ = listener.accept()
            except OSError:
                return
            self._conns.append(conn)
            threading.Thread(target=self._client, args=(conn,), daemon=True).start()

    def _send(self, conn: socket.socket, obj: dict) -> None:
        try:
            conn.sendall((json.dumps(obj) + "\n").encode())
        except OSError:
            pass

    def _client(self, conn: socket.socket) -> None:
        try:
            with conn, conn.makefile("rb") as lines:
                for line in lines:
                    while self.frozen.is_set():
                        time.sleep(0.01)
                    self._handle(conn, json.loads(line))
        except OSError:
            pass
        finally:  # end of file from a UI: it has gone
            with self._lock:
                self._streams = [s for s in self._streams if s[0] is not conn]

    def _handle(self, conn: socket.socket, msg: dict) -> None:
        cmd = msg.get("cmd")
        if cmd not in FIELDS:
            self.complaints.append(f"unknown command {msg}")
            self._send(conn, {"ok": False, "error": f"unknown cmd {cmd!r}"})
            return
        if extra := set(msg) - {"cmd"} - FIELDS[cmd]:
            self.complaints.append(f"{cmd} has no field {extra}")
        if cmd == "status":
            self.asked += 1
        else:
            self.seen.append(msg)
        if cmd in self.replies:
            self._send(conn, self.replies[cmd])
            return
        if cmd == "subscribe":
            events = [e for e in msg.get("events") or [] if e in EXTRAS]
            self._send(conn, {"ok": True, "subscribed": True, "events": events, **self.state})
            with self._lock:
                self._streams.append((conn, set(events), msg.get("ui") or ""))
            return
        self._send(conn, self._answer(cmd, msg))
        if cmd == "reload":
            self.emit("changed", "config")
        elif cmd == "mute":
            self.emit("changed", "muted")
        elif cmd == "quit":
            self.emit("quit", "user")
            self.stop()

    def _answer(self, cmd: str, msg: dict) -> dict:
        if cmd == "status":
            return {"ok": True, **self.state}
        if cmd in ("press", "release"):
            down = cmd == "press"
            self.emit("key", "down" if down else "up")
            self.emit("status", "listening" if down else "transcribing")
            return {"ok": True, "action": msg["action"], "pressed": down}
        if cmd == "cancel" and not msg.get("speech_only"):
            self.emit("hide")
        if cmd == "mute":
            self.state["muted"] = msg["on"]
            return {"ok": True, "muted": msg["on"]}
        if cmd == "move-overlay":
            self.emit("move_overlay")
        if cmd == "unpin" and self.state["pinned"]:
            self.state["pinned"] = False
            self.emit("hide")
        if cmd == "show-last":
            self.state["pinned"] = "overlay" in self.surfaces
            self.emit("show_last", json.dumps({"question": "where", "answer": "Area18"}))
            return {"ok": True, "pinned": self.state["pinned"], "has_answer": True,
                    "state": "pinned" if self.state["pinned"] else "shown in the tray"}
        if cmd == "reload":
            return {"ok": True, "restart": self.restart}
        if cmd == "devices":
            return {"ok": True, "inputs": [{"id": "alsa_input.yeti", "name": "Blue Yeti"}]}
        if cmd == "mic-test":
            return {"ok": True, "peak": 0.42, "seconds": 3.0, "text": "testing one two",
                    "failed": ""}
        if cmd == "say" and msg.get("stop"):
            self.finish(stopped=True)
        elif cmd == "say":
            self.finish(stopped=True)  # a newer one ends it
            sample = self._sample = (threading.Event(), [])
            sample[0].wait(10)
            return {"ok": True, "played": True, "stopped": True in sample[1]}
        return {"ok": True}


if __name__ == "__main__":
    engine = FakeEngine(sys.argv[1]).start()
    print(os.getpid(), flush=True)
    threading.Event().wait()
