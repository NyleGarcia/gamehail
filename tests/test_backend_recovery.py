"""PersistentBackend replaces a claude child whose MCP session has died.

Children are a small stand-in script replaying event lines, so the real process, pipe
and reader-thread handling runs. fixtures/mcp_invalid_session.jsonl is a real turn
captured from claude 2.1.346 against an MCP server that had started answering 400
"mcp: invalid session ID header" (ids and account details stripped).
"""

from __future__ import annotations

import json
import logging
import sys
import threading
from pathlib import Path

import pytest

from gamehail.backends import claude_cli

from gamehail.backends.claude_cli import PersistentBackend, _McpWatch
from gamehail.config import BackendConfig

CAPTURED = [json.loads(line) for line in
            (Path(__file__).parent / "fixtures/mcp_invalid_session.jsonl").read_text().splitlines()]

# argv[0]'s directory holds plan.json: per child, per question, the events to emit.
# {"wait": name} blocks until that file exists; {"exit": true} ends the child.
FAKE_CLAUDE = """#!{python}
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(here + "/spawns", "a") as f:
    f.write("x")
child = os.path.getsize(here + "/spawns") - 1
turns = json.load(open(here + "/plan.json"))[child]
for events, line in zip(turns, sys.stdin):
    with open(here + "/asked", "a") as f:
        f.write(json.dumps([child, json.loads(line)["message"]["content"][0]["text"]]) + "\\n")
    for ev in events:
        if "wait" in ev:
            while not os.path.exists(here + "/" + ev["wait"]):
                time.sleep(0.01)
        elif "exit" in ev:
            sys.exit(0)
        else:
            print(json.dumps(ev), flush=True)
sys.stdin.read()
"""


def init(status="connected", source="dynamic"):
    return {"type": "system", "subtype": "init",
            "mcp_servers": [{"name": "codex", "status": status, "source": source}]}


def text(t):
    return {"type": "stream_event", "event": {
        "type": "content_block_delta", "delta": {"type": "text_delta", "text": t}}}


def result(t=""):
    return {"type": "result", "is_error": False, "result": t}


def tool(content, *, is_error=True, name="mcp__codex__price", source="downstream_error"):
    return [
        {"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": name, "input": {}}]}},
        {"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "is_error": is_error,
             "content": content}]},
         "tool_result_meta": [{"id": "t1", "mcp_error_source": source}]},
    ]


def answer(t):
    return [init(), text(t), result(t)]


DEAD = tool("Error POSTing to endpoint: mcp: invalid session ID header")


class Fake:
    def __init__(self, tmp_path, monkeypatch):
        self.dir = tmp_path
        exe = tmp_path / "claude"
        exe.write_text(FAKE_CLAUDE.format(python=sys.executable))
        exe.chmod(0o755)
        monkeypatch.setenv("GAMEHAIL_CLAUDE_BIN", str(exe))
        self.backend = PersistentBackend(BackendConfig(timeout_s=10))

    def plan(self, *children):
        (self.dir / "plan.json").write_text(json.dumps(children))

    def ask(self, q):
        chunks = list(self.backend.ask(q))
        assert [c.final for c in chunks].count(True) == 1 and chunks[-1].final
        return "".join(c.text for c in chunks)

    @property
    def asked(self):
        return [tuple(json.loads(x)) for x in (self.dir / "asked").read_text().splitlines()]


@pytest.fixture
def fake(tmp_path, monkeypatch):
    f = Fake(tmp_path, monkeypatch)
    yield f
    f.backend.close()


def failure_in(events):
    watch = _McpWatch()
    return next((r for r in map(watch.tool_failure, events) if r), None)


# -- detector --------------------------------------------------------------
def test_detects_the_captured_failure():
    assert failure_in(CAPTURED) == (
        "mcp__starorg-codex__price: Error POSTing to endpoint: mcp: invalid session ID header")


@pytest.mark.parametrize("content", [
    # observed from the CLI
    "Error POSTing to endpoint: upstream connect error",  # was a 503
    "ECONNREFUSED: Unable to connect. Is the computer able to access the url?",
    'MCP server "starorg-codex" is not connected',
    # a gateway reporting its lost upstream as a tool error
    [{"type": "text", "text": "mcp: invalid session ID header"}],
    "MCP error -32001: Session not found",
    "MCP error -32000: Connection closed",
    "HTTP 503 from upstream",
    "502 Bad Gateway",
])
def test_detects_connection_errors(content):
    assert failure_in(tool(content))


def test_trusts_the_unreachable_marker_whatever_the_text():
    assert failure_in(tool("something new", source="downstream_unreachable"))


@pytest.mark.parametrize("events", [
    tool("unknown commodity: check 503 spelling"),  # observed: also "downstream_error"
    tool("MCP error -32602: Invalid params"),
    tool("mission text: session expired, connection refused", is_error=False),
    tool("ECONNREFUSED", name="Read"),
])
def test_ignores_everything_else(events):
    assert failure_in(events) is None


# -- recovery --------------------------------------------------------------
def test_replays_question_once_on_a_fresh_child(fake, caplog):
    caplog.set_level(logging.INFO)
    fake.plan([answer("one"), CAPTURED], [answer("two"), answer("three")])
    assert [fake.ask(q) for q in ("q1", "q2", "q3")] == ["one", "two", "three"]
    assert fake.asked == [(0, "q1"), (0, "q2"), (1, "q2"), (1, "q3")]
    (record,) = [r for r in caplog.records if "restarting" in r.getMessage()]
    assert record.levelno == logging.WARNING
    assert "invalid session ID header" in record.getMessage()


def test_never_retries_twice_but_next_question_gets_a_fresh_child(fake):
    down = [init(), *DEAD, text("service down"), result()]
    fake.plan([answer("one"), down], [down], [answer("back")])
    assert fake.ask("q1") == "one"
    assert fake.ask("q2") == "service down"
    assert fake.asked == [(0, "q1"), (0, "q2"), (1, "q2")]
    assert fake.ask("q3") == "back"
    assert fake.asked[3:] == [(2, "q3")]


def test_server_down_on_a_new_child_is_not_replayed(fake):
    """A new child cannot hold a dead session, so a second one would only add delay."""
    down = [init(), *DEAD, text("service down"), result()]
    fake.plan([down], [down], [answer("back")])
    assert [fake.ask(q) for q in ("q1", "q2", "q3")] == ["service down", "service down", "back"]
    assert fake.asked == [(0, "q1"), (1, "q2"), (2, "q3")]


def test_no_replay_once_text_was_streamed(fake, caplog):
    fake.plan([[init(), text("Looking. "), *DEAD, text("It is down."), result()]],
              [answer("back")])
    assert fake.ask("q1") == "Looking. It is down."
    assert fake.asked == [(0, "q1")]
    assert fake.ask("q2") == "back"
    assert fake.asked == [(0, "q1"), (1, "q2")]
    assert sum("restarting" in r.getMessage() for r in caplog.records) == 1


def test_ordinary_tool_error_keeps_the_session(fake):
    fake.plan([[init(), *tool("unknown commodity"), text("No such thing."), result()],
               answer("two")])
    assert [fake.ask("q1"), fake.ask("q2")] == ["No such thing.", "two"]
    assert fake.asked == [(0, "q1"), (0, "q2")]


def test_server_dropped_from_a_warm_child_restarts_it(fake):
    fake.plan([answer("one"), [init("failed"), text("disconnected"), result()]],
              [answer("two")])
    assert [fake.ask("q1"), fake.ask("q2")] == ["one", "two"]


@pytest.mark.parametrize("turn", [init("failed"), init("failed", source="claudeai")])
def test_server_down_at_startup_does_not_delay_the_answer(fake, turn):
    fake.plan([[turn, text("hi"), result()], answer("two")])
    assert [fake.ask("q1"), fake.ask("q2")] == ["hi", "two"]
    assert fake.asked == [(0, "q1"), (0, "q2")]


def test_first_chunk_is_not_held_back(fake):
    fake.plan([[init(), text("first"), {"wait": "go"}, text(" second"), result()]])
    chunks = fake.backend.ask("q1")
    got = []
    t = threading.Thread(target=lambda: got.append(next(chunks)))
    t.start()
    t.join(5)  # the child is still blocked mid-answer
    early = list(got)
    (fake.dir / "go").touch()
    t.join()
    assert [c.text for c in early] == ["first"]
    assert "".join(c.text for c in chunks) == " second"


def test_timed_out_turn_does_not_leak_into_the_next(fake):
    fake.plan([[init(), {"wait": "never"}]], [answer("two")])
    fake.backend.cfg.timeout_s = 0.5
    assert fake.ask("q1") == "[backend timeout]"
    fake.backend.cfg.timeout_s = 10
    assert fake.ask("q2") == "two"


def test_old_childs_end_of_stream_stays_out_of_the_new_queue(fake):
    """The reader used to look its queue up late, so a replaced child could end the
    replacement's turn with an empty answer."""
    fake.plan([[*answer("one"), {"exit": True}]], [answer("two")])
    assert fake.ask("q1") == "one"
    old_queue, reader = fake.backend._lines, fake.backend._reader
    fake.backend.reset()
    assert fake.ask("q2") == "two"
    reader.join(5)
    assert old_queue.get(timeout=5) is None
    assert fake.backend._lines.empty()


# -- fallback server -------------------------------------------------------
@pytest.fixture
def spare(fake, monkeypatch, tmp_path):
    """A backend with a fallback; `up` says whether the hosted server answers."""
    fake.backend.cfg.mcp_config = tmp_path / "hosted.json"
    fake.backend.cfg.mcp_fallback = tmp_path / "spare.json"
    fake.up, fake.used = True, []
    monkeypatch.setattr(claude_cli, "reachable", lambda _c: fake.up)
    build = claude_cli.build_argv
    monkeypatch.setattr(claude_cli, "build_argv", lambda cfg, **kw: (
        fake.used.append(cfg.mcp_config.stem), build(cfg, **kw))[1])
    return fake


def test_a_hiccup_stays_on_the_hosted_server(spare):
    spare.plan([answer("one"), [init(), *DEAD]], [answer("two")])
    assert [spare.ask("q1"), spare.ask("q2")] == ["one", "two"]
    assert spare.used == ["hosted", "hosted"]


def test_a_server_that_is_down_is_swapped_out_and_back(spare):
    spare.plan([answer("one"), [init(), *DEAD]], [answer("two"), answer("three")],
               [answer("four")])
    assert spare.ask("q1") == "one"
    spare.up = False
    assert [spare.ask("q2"), spare.ask("q3")] == ["two", "three"]
    spare.up = True
    spare.backend._checked_at -= spare.backend.RECHECK_S + 1
    assert spare.ask("q4") == "four"
    assert spare.used == ["hosted", "spare", "hosted"]


def test_a_server_down_at_the_first_question_is_swapped_at_once(spare):
    spare.up = False
    spare.plan([[init(), *DEAD, text("service down"), result()]], [answer("from the spare")])
    assert spare.ask("q1") == "from the spare"
    assert spare.used == ["hosted", "spare"]


def test_a_failing_fallback_is_not_retried_forever(spare):
    down = [init(), *DEAD, text("service down"), result()]
    spare.up = False
    spare.plan([down], [down])
    assert spare.ask("q1") == "service down"
    assert spare.used == ["hosted", "spare"]
