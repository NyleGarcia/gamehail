---
title: Backend modes
tags: [backend, claude]
updated: 2026-12-25
---

# Backend modes

Both modes run the `claude` CLI headless, so cost comes out of the Claude Code
subscription rather than API credits. They share `build_argv()` in
`backends/claude_cli.py`.

Common flags and why:

| flag | reason |
|---|---|
| `-p --output-format stream-json --include-partial-messages --verbose` | token-level deltas, so TTS can start mid-answer |
| `--system-prompt` + `--setting-sources ""` + `--disable-slash-commands` | replaces the CLAUDE.md / skills preamble (~19k input tokens measured) with a short in-game prompt |
| `--restricted` | removes Bash and the other code-running tools; the assistant only needs MCP + `Read` |
| `--permission-mode dontAsk --permission-prompts none` | nothing can block on a prompt nobody will see mid-game |
| `--mcp-config` | the game's servers, and the server for [your notes](games.md#your-notes) if there is a folder |
| `--allowed-tools` | explicit allow list, e.g. `Read mcp__starorg-codex` |
| `--no-session-persistence` | game chatter does not belong in the resume picker |

The child runs in the work directory. With `--restricted`, Read opens only what is below that and
each `--add-dir`.

## oneshot

`claude -p … --session-id <uuid> "<question>"` per question, stdout parsed until the
`result` event. Stateless; each question re-pays the prompt-cache write.

## persistent

One process started with `--input-format stream-json`; each question is written to
stdin as a `{"type":"user", …}` line and stdout is drained until that turn's `result`.

Measured here: 2.9s for the first turn, 1.07s for the second, with 13.4k tokens served
from cache. The process is recycled after `backend.max_turns` questions, and restarted
automatically if the pipe breaks.

## When the game's MCP server restarts

A warm `claude` child keeps the MCP session it opened, so a server restart used to make
every later lookup fail until `gamehail ctl reset`. The persistent backend now spots a
rejected session or unreachable server in the tool results, replaces the child and asks
the same question once more, provided nothing has been spoken yet. Otherwise the child
is replaced before the next question. Earlier conversation is lost, as with a reset.
