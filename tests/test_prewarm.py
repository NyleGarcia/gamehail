"""Slow game data is read in the background, again whenever the game itself starts."""

from __future__ import annotations

import json
import sys
import threading
from types import SimpleNamespace

import pytest

from gamehail import gamemodules, prewarm

SERVER = """
import json, sys
log = open(sys.argv[1], "a")
for line in sys.stdin:
    m = json.loads(line)
    if m["method"] == "tools/call":
        log.write(m["params"]["name"] + "\\n"); log.flush()
        if m["params"]["name"] == "die": sys.exit(1)
        if m["params"]["name"] == "hang": continue
    if "id" in m:
        print("noise"); print(json.dumps({"id": m["id"], "result": {}}), flush=True)
""".replace("\\\\", "\\")


@pytest.fixture
def server(tmp_path):
    script, log = tmp_path / "server.py", tmp_path / "calls"
    script.write_text(SERVER)
    log.touch()
    return {"command": sys.executable, "args": [str(script), str(log)]}, log


def test_calls_run_in_order(server):
    entry, log = server
    assert prewarm.run(entry, [["a", {}], ["b", {"x": 1}]], threading.Event()) == 2
    assert log.read_text().split() == ["a", "b"]


def test_a_server_that_dies_ends_the_pass(server):
    entry, log = server
    assert prewarm.run(entry, [["a", {}], ["die", {}], ["b", {}]], threading.Event()) == 1


def test_shutdown_does_not_wait_for_a_slow_lookup(server):
    entry, _ = server
    stop = threading.Event()
    threading.Timer(0.3, stop.set).start()
    assert prewarm.run(entry, [["hang", {}], ["b", {}]], stop) == 0


def warmer(tmp_path, servers, allowed):
    config = tmp_path / "mcp.json"
    config.write_text(json.dumps({"mcpServers": servers}))
    learned = []
    pipe = SimpleNamespace(
        cfg=SimpleNamespace(backend=SimpleNamespace(
            mcp_config=config, mcp_fallback=None, allowed_tools=allowed)),
        names_learned=learned.append)
    return prewarm.Prewarmer(pipe), learned


NAMES = {"content": [{"type": "text", "text": json.dumps(
    {"build": "1", "names": {"ores": ["Zorbium"], "harvestables": []}})}]}


def test_each_server_gets_only_the_calls_it_is_allowed(server, tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))
    entry, log = server
    module = SimpleNamespace(id="sc", name="SC", names_tool="guide",
                             prewarm=[["shops", {}], ["mine", {}]])
    monkeypatch.setattr(prewarm, "call_hosted", lambda s, tool: NAMES)
    w, learned = warmer(tmp_path, {"local": entry, "far": {"url": "https://x"}},
                        ["mcp__far", "mcp__local__shops"])
    w._warm(module)
    assert log.read_text().split() == ["shops"]     # not mine, and names came from far
    assert learned == ["sc"]


def test_names_fall_back_to_the_local_server(server, tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))
    entry, log = server

    def down(*_):
        raise OSError("down")
    monkeypatch.setattr(prewarm, "call_hosted", down)
    w, _ = warmer(tmp_path, {"local": entry, "far": {"url": "https://x"}},
                  ["mcp__far", "mcp__local"])
    w._warm(SimpleNamespace(id="sc", name="SC", names_tool="guide", prewarm=[]))
    assert log.read_text().split() == ["guide"]


def test_warms_at_startup_and_when_the_game_starts_but_not_the_launcher_twice(monkeypatch):
    module = SimpleNamespace(id="sc", name="SC", detect=["Launcher", "Game.exe"], prewarm=[["a", {}]])
    # launcher already open / game starts / game keeps running / game closes / starts again
    script = [["Launcher"], ["Launcher", "Game.exe"], ["Launcher", "Game.exe"], ["Launcher"],
              ["Launcher", "Game.exe"]]
    warmed = []
    warmer = prewarm.Prewarmer(SimpleNamespace(module=module))
    step = iter(range(len(script)))

    def running():
        try:
            warmer.now = next(step)
        except StopIteration:
            warmer._stop.set()
        return script[warmer.now]
    monkeypatch.setattr(gamemodules, "running_processes", running)
    monkeypatch.setattr(prewarm, "POLL_S", 0)
    monkeypatch.setattr(prewarm, "SETTLE_S", 0)
    monkeypatch.setattr(warmer, "_warm", lambda m: warmed.append(warmer.now))
    warmer._loop()
    assert warmed == [0, 1, 4]


def test_star_citizen_lists_wellformed_calls():
    calls = gamemodules.discover()["star-citizen"].prewarm
    assert calls and all(isinstance(t, str) and isinstance(a, dict) for t, a in calls)


@pytest.fixture
def hosted():
    """A streamable-HTTP MCP server that insists on its session and token."""
    from http.server import BaseHTTPRequestHandler, HTTPServer

    ended = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            m = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            ok = self.headers["Authorization"] == "Bearer t" and (
                m["method"] == "initialize" or self.headers["Mcp-Session-Id"] == "s1")
            self.send_response(200 if ok else 401)
            self.send_header("Mcp-Session-Id", "s1")
            self.end_headers()
            if ok and "id" in m:
                reply = {"id": m["id"], "result": {"tool": m["params"].get("name")}}
                self.wfile.write(f"event: message\ndata: {json.dumps(reply)}\n\n".encode())

        def do_DELETE(self):
            ended.append(self.headers["Mcp-Session-Id"])
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield SimpleNamespace(url=f"http://127.0.0.1:{server.server_port}/mcp/", ended=ended)
    server.shutdown()


def test_a_hosted_server_is_asked_over_http(hosted):
    entry = {"url": hosted.url, "headers": {"Authorization": "Bearer t"}}
    assert prewarm.call_hosted(entry, "voice_guide") == {"tool": "voice_guide"}
    assert hosted.ended == ["s1"]       # nothing left open on the gateway


def test_a_refused_token_is_an_oserror(hosted):
    with pytest.raises(OSError):
        prewarm.call_hosted({"url": hosted.url, "headers": {"Authorization": "Bearer no"}}, "x")
