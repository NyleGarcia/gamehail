"""Drive the `claude` CLI in headless mode.

Two modes, same argv builder:

* :class:`OneshotBackend` spawns `claude -p ... --output-format stream-json` per query.
  No context carried between questions; ~3s to first answer.
* :class:`PersistentBackend` keeps one `claude -p --input-format stream-json` process
  alive and writes each question to its stdin. Follow-up turns land in ~1s because the
  prompt prefix (system prompt + MCP tool schemas) stays cached server-side.
"""

from __future__ import annotations

import dataclasses
import time
import json
import logging
import os
import queue
import re
import shutil
import subprocess
import threading
import uuid
from pathlib import Path
from typing import Any, Callable, Iterator

from ..config import BackendConfig
from .base import Chunk, ToolCall

log = logging.getLogger(__name__)


def _claude_bin() -> str:
    exe = os.environ.get("GAMEHAIL_CLAUDE_BIN") or shutil.which("claude")
    if not exe:
        raise RuntimeError("`claude` CLI not found on PATH (set GAMEHAIL_CLAUDE_BIN)")
    return exe


def build_argv(cfg: BackendConfig, *, streaming_stdin: bool) -> list[str]:
    argv = [
        _claude_bin(),
        "-p",
        "--output-format", "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--model", cfg.model,
        "--system-prompt", cfg.system_prompt,
        "--permission-mode", cfg.permission_mode,
        "--permission-prompts", "none",
        "--setting-sources", "",
        "--disable-slash-commands",
        "--no-session-persistence",
    ]
    if streaming_stdin:
        argv += ["--input-format", "stream-json"]
    if cfg.restricted:
        argv.append("--restricted")
    if cfg.effort:
        argv += ["--effort", cfg.effort]
    if cfg.mcp_config:
        argv += ["--mcp-config", str(cfg.mcp_config)]
    if cfg.allowed_tools:
        argv += ["--allowed-tools", *cfg.allowed_tools]
    for d in cfg.add_dirs:
        argv += ["--add-dir", str(d)]
    return argv


def _compose(prompt: str, images: list[Path] | None) -> str:
    if not images:
        return prompt
    paths = "\n".join(f"- {p}" for p in images)
    return (
        f"{prompt}\n\nScreenshots from the running game (read them with the Read tool):\n{paths}"
    )


# What a dead MCP connection looks like in a failed tool_result. The first three groups
# are the CLI's own wording (captured from 2.1.346 against a server that answered 400,
# 503, 404 and then nothing at all); the HTTP status is usually *not* in the text, only
# the response body after "Error POSTing to endpoint:". The rest covers gateways that
# answer the call themselves and report the lost upstream as a tool error.
_MCP_DEAD = re.compile(
    r"error posting to endpoint"
    r"|\bE(?:CONN\w+|HOSTUNREACH|NETUNREACH|NOTFOUND|TIMEDOUT|PIPE)\b"
    r"|mcp server .{0,80}not connected"
    r"|(?:invalid|unknown|expired|no valid) session"
    r"|session (?:id )?(?:was |is |has )?(?:not found|invalid|expired|terminated)"
    r"|connection (?:refused|reset|closed)"
    r"|(?:http|status|status code|error)[\s:=(/]{1,3}50[234]\b"
    r"|\b50[234] (?:bad gateway|service (?:temporarily )?unavailable|gateway time-?out)",
    re.IGNORECASE,
)


def _blocks(ev: dict[str, Any]) -> list[dict[str, Any]]:
    content = (ev.get("message") or {}).get("content")
    return [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []


def _result_text(block: dict[str, Any], sep: str = "") -> str:
    text = block.get("content") or ""
    if isinstance(text, list):
        text = sep.join(str(t.get("text", "")) for t in text if isinstance(t, dict))
    return str(text)


class _CallLog:
    """Keeps a turn's successful MCP calls. Results stay unparsed: this runs mid-stream."""

    def __init__(self) -> None:
        self._open: dict[str, dict[str, Any]] = {}
        self.calls: list[ToolCall] = []

    def see(self, ev: dict[str, Any]) -> None:
        if ev.get("type") not in ("assistant", "user"):
            return
        for b in _blocks(ev):
            if b.get("type") == "tool_use" and str(b.get("name")).startswith("mcp__"):
                self._open[b.get("id", "")] = b
            elif b.get("type") == "tool_result":
                use = self._open.pop(b.get("tool_use_id", ""), None)
                if use and not b.get("is_error"):
                    args = use.get("input")
                    self.calls.append(ToolCall(use["name"], args if isinstance(args, dict) else {},
                                               _result_text(b)))


class _McpWatch:
    """Spots a dead MCP connection in one turn's events.

    An ordinary tool error ("unknown commodity") has the same shape and even the same
    `mcp_error_source` ("downstream_error") as a rejected session, so the text decides.
    """

    def __init__(self) -> None:
        self._mcp_calls: dict[str, str] = {}  # tool_use id -> tool name

    def tool_failure(self, ev: dict[str, Any]) -> str | None:
        """Reason, if this event is an MCP tool call failing on its connection."""
        kind = ev.get("type")
        if kind not in ("assistant", "user"):
            return None
        blocks = _blocks(ev)
        if kind == "assistant":
            for b in blocks:
                if b.get("type") == "tool_use" and str(b.get("name")).startswith("mcp__"):
                    self._mcp_calls[b.get("id", "")] = b["name"]
            return None
        unreachable = {
            m.get("id") for m in ev.get("tool_result_meta") or []
            if m.get("mcp_error_source") == "downstream_unreachable"
        }
        for b in blocks:
            if b.get("type") != "tool_result" or not b.get("is_error"):
                continue
            name = self._mcp_calls.get(b.get("tool_use_id", ""))
            if name is None:
                continue
            text = _result_text(b, " ")
            if b["tool_use_id"] in unreachable or _MCP_DEAD.search(text):
                return f"{name}: {' '.join(text.split())[:200]}"
        return None

    @staticmethod
    def failed_server(ev: dict[str, Any]) -> str | None:
        """Reason, if the turn's init event says one of *our* servers is down.

        "dynamic" is --mcp-config; the account's claude.ai connectors are listed too and
        are none of our business.
        """
        if ev.get("type") != "system" or ev.get("subtype") != "init":
            return None
        for srv in ev.get("mcp_servers") or []:
            if srv.get("source", "dynamic") == "dynamic" and srv.get("status") == "failed":
                return f"MCP server {srv.get('name')} not connected"
        return None


class _McpSessionLost(Exception):
    """Abandon the current turn: its MCP connection is dead and nothing was said yet."""


def _events_to_chunks(
    lines: Iterator[str],
    on_event: Callable[[dict[str, Any], bool], None] | None = None,
) -> Iterator[Chunk]:
    """Translate a claude stream-json event stream into text chunks.

    Prefers `content_block_delta` partials so speech can start before the answer is
    complete, and falls back to the terminal `result` payload when no partials arrived.

    `on_event(event, streamed)` sees every event first, with whether any text has been
    yielded yet; an exception it raises ends the turn.
    """
    streamed = False
    call_log = _CallLog()
    for line in lines:
        line = line.strip()
        if not line:
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            log.debug("non-json line from claude: %.120s", line)
            continue

        if on_event:
            on_event(ev, streamed)
        call_log.see(ev)
        kind = ev.get("type")
        if kind == "stream_event":
            inner = ev.get("event", {})
            if inner.get("type") == "content_block_delta":
                delta = inner.get("delta", {})
                if delta.get("type") == "text_delta" and delta.get("text"):
                    streamed = True
                    yield Chunk(delta["text"])
        elif kind == "result":
            text = ev.get("result") or ""
            calls = tuple(call_log.calls)
            if ev.get("is_error"):
                yield Chunk(f"[backend error] {text}".strip(), final=True, calls=calls)
            elif streamed:
                yield Chunk("", final=True, calls=calls)
            else:
                yield Chunk(text, final=True, calls=calls)
            return
    yield Chunk("", final=True, calls=tuple(call_log.calls))


class OneshotBackend:
    """One `claude` process per question. Stateless, simplest, slowest to first token."""

    def __init__(self, cfg: BackendConfig):
        self.cfg = cfg
        self._proc: subprocess.Popen[str] | None = None

    def ask(self, prompt: str, images: list[Path] | None = None) -> Iterator[Chunk]:
        argv = build_argv(self.cfg, streaming_stdin=False)
        argv += ["--session-id", str(uuid.uuid4()), _compose(prompt, images)]
        log.debug("oneshot argv: %s", argv)
        self._proc = subprocess.Popen(
            argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1
        )
        try:
            assert self._proc.stdout is not None
            yield from _events_to_chunks(iter(self._proc.stdout.readline, ""))
        finally:
            self.close()

    def reset(self) -> None:  # stateless already
        pass

    def close(self) -> None:
        proc, self._proc = self._proc, None
        if proc and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def reachable(config: Path | None, timeout: float = 4.0) -> bool:
    """Whether every hosted server in an mcp.json completes the MCP handshake."""
    from ..prewarm import session

    try:
        servers = json.loads(config.read_text())["mcpServers"].values() if config else []
        for server in servers:
            if server.get("url"):
                with session(server, timeout):
                    pass
    except (OSError, ValueError, KeyError):
        return False
    return True


class PersistentBackend:
    """One long-lived `claude` process fed over stdin. Warm cache, ~1s follow-ups.

    The child keeps its MCP session id for life, so a restarted MCP server can leave it
    failing every tool call. A turn that hits that is replayed once on a fresh child if
    nothing was said yet; otherwise the child is replaced before the next question.

    With `mcp_fallback` set, a server that is really down is swapped for the fallback,
    and swapped back once it answers again. This is decided here, not by the model: told
    it might use a second server, it kept to it after a single hiccup.
    """

    RECHECK_S = 60.0

    def __init__(self, cfg: BackendConfig):
        self.cfg = cfg
        self._proc: subprocess.Popen[str] | None = None
        self._lines: queue.Queue[str | None] = queue.Queue()
        self._reader: threading.Thread | None = None
        self._lock = threading.Lock()
        self._turns = 0
        self._stale: str | None = None  # why this child must not take another question
        self._on_fallback = False
        self._checked_at = 0.0

    # -- process lifecycle -------------------------------------------------
    def _ensure(self) -> subprocess.Popen[str]:
        if self._proc and self._proc.poll() is None:
            return self._proc
        cfg = self.cfg
        if self._on_fallback and cfg.mcp_fallback:
            cfg = dataclasses.replace(cfg, mcp_config=cfg.mcp_fallback)
        argv = build_argv(cfg, streaming_stdin=True)
        log.debug("persistent argv: %s", argv)
        self._proc = subprocess.Popen(
            argv,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        self._lines = queue.Queue()
        self._turns = 0
        self._stale = None
        self._reader = threading.Thread(
            target=self._pump, args=(self._proc, self._lines), name="claude-stdout", daemon=True
        )
        self._reader.start()
        return self._proc

    @staticmethod
    def _pump(proc: subprocess.Popen[str], lines: queue.Queue[str | None]) -> None:
        # Bound to its own queue: a replaced child's late output, and above all its
        # end-of-stream None, must not land in the next child's turn.
        assert proc.stdout is not None
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)  # process exited

    def _drain(self) -> Iterator[str]:
        """Yield stdout lines until the current turn's `result` event is consumed."""
        lines = self._lines
        while True:
            item = lines.get(timeout=self.cfg.timeout_s)
            if item is None:
                return
            yield item

    def _send(self, line: str) -> None:
        proc = self._ensure()
        assert proc.stdin is not None
        proc.stdin.write(line)
        proc.stdin.flush()

    # -- Backend protocol --------------------------------------------------
    def ask(self, prompt: str, images: list[Path] | None = None) -> Iterator[Chunk]:
        with self._lock:
            if self._stale:
                log.warning("restarting claude session before this question: %s", self._stale)
                self._pick_server()
                self.reset()
            elif self._on_fallback and time.monotonic() - self._checked_at > self.RECHECK_S:
                self._pick_server()
                if not self._on_fallback:
                    self.reset()
            elif self.cfg.max_turns and self._turns >= self.cfg.max_turns:
                log.info("persistent session hit max_turns=%s, restarting", self.cfg.max_turns)
                self.reset()
            line = json.dumps({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": _compose(prompt, images)}],
                },
            }) + "\n"
            try:
                yield from self._turn(line, may_retry=True)
            except _McpSessionLost as lost:
                log.warning("restarting claude session and retrying the question: %s", lost)
                self._pick_server()
                self.reset()
                yield from self._turn(line, may_retry=False)

    def _pick_server(self) -> None:
        """Hosted server or fallback, by whether the hosted one answers right now."""
        if not self.cfg.mcp_fallback:
            return
        was, self._on_fallback = self._on_fallback, not reachable(self.cfg.mcp_config)
        self._checked_at = time.monotonic()
        if was != self._on_fallback:
            log.warning("game data now comes from the %s server",
                        "fallback" if self._on_fallback else "hosted")

    def _turn(self, line: str, *, may_retry: bool) -> Iterator[Chunk]:
        """Send one question and stream its answer.

        Raises _McpSessionLost, only if `may_retry` and before the first chunk, when the
        MCP connection turns out to be dead.
        """
        try:
            self._send(line)
        except (BrokenPipeError, ValueError):
            self.reset()
            self._send(line)
        reused = self._turns > 0
        self._turns += 1
        watch = _McpWatch()

        def on_event(ev: dict[str, Any], streamed: bool) -> None:
            # A server that is down from a child's very first turn is simply down, and
            # the CLI keeps reconnecting on its own: another restart would only add delay.
            # With a fallback to turn to, it is worth knowing at once.
            swappable = bool(self.cfg.mcp_fallback) and not self._on_fallback
            reason = watch.failed_server(ev) if reused or swappable else None
            reason = reason or watch.tool_failure(ev)
            if reason:
                self._stale = reason
                # Only a warm child can hold a dead session; on a new one the server is
                # simply down, and a second child would fail the same way.
                if (reused or swappable) and may_retry and not streamed:
                    raise _McpSessionLost(reason)

        try:
            yield from _events_to_chunks(self._drain(), on_event)
        except queue.Empty:
            # Still mid-turn: the late answer would be read as the next question's.
            self._stale = "turn timed out"
            yield Chunk("[backend timeout]", final=True)

    def reset(self) -> None:
        self.close()

    def close(self) -> None:
        proc, self._proc = self._proc, None
        if not proc:
            return
        try:
            if proc.stdin:
                proc.stdin.close()
        except OSError:
            pass
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def make_backend(cfg: BackendConfig):
    if cfg.mode == "oneshot":
        return OneshotBackend(cfg)
    if cfg.mode == "persistent":
        return PersistentBackend(cfg)
    raise ValueError(f"unknown backend mode: {cfg.mode!r} (want 'persistent' or 'oneshot')")
