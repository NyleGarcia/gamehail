"""Settings that are not saved yet: what the prompt would be, and an answer to try them with.

Nothing here touches the conversation in progress, speech, the overlay or the last answer. The
Rust twin is `rust/crates/gamehaild/src/drafts.rs`.
"""

from __future__ import annotations

import dataclasses
import os
import threading
import time
from collections.abc import Callable
from typing import Any

from . import gamemodules, names, notes
from .advanced import Advanced, Setup, within, set_up
from .backends.base import ToolCall
from .backends.claude_cli import PersistentBackend
from .config import BackendConfig, Config
from .outputs import shared_channels

TIME_LIMIT_S = 60.0
_NOTES_PREFIX = f"mcp__{notes.SERVER}__"


class DraftError(Exception):
    """Why there is no prompt or no answer, in words."""


@dataclasses.dataclass(frozen=True)
class Drafted:
    module: gamemodules.GameModule
    advanced: Advanced
    setup: Setup
    listing: notes.Listing | None

    @property
    def warnings(self) -> list[str]:
        folder = self.listing.problems if self.listing else ()
        return [*self.advanced.problems, *(f"knowledge_dir: {p}" for p in folder)]


def draft(cfg: Config, own: BackendConfig, active: gamemodules.GameModule | None, game: str,
          advanced: dict[str, Any]) -> Drafted:
    """`game` (the active one if empty) with the saved settings and `advanced` over them, key
    by key. `own` is the player's `[backend]` as in the files."""
    module = active if not game or (active and game == active.id) \
        else gamemodules.discover().get(game)
    if module is None:
        raise DraftError(f"unknown game '{game}'" if game else "no game module is active")
    parsed = Advanced.parse({**cfg.advanced.get(module.id, {}), **advanced})
    listing = notes.listing(parsed.knowledge_dir) if parsed.knowledge_dir else None
    if listing and within(listing.root or str(parsed.knowledge_dir),
                           os.path.realpath(cfg.work_dir)):
        # Every child may read there, also the one that answers for others.
        problem = "knowledge_dir: inside the work directory, ignored; choose another folder"
        parsed = dataclasses.replace(parsed, knowledge_dir=None,
                                     problems=(*parsed.problems, problem))
        listing = None
    setup = set_up(own, module, names.load(module.id), parsed, listing,
                   module.mcp_config_path(cfg.work_dir))
    return Drafted(module, parsed, setup, listing)


def prompt(cfg: Config, own: BackendConfig, active: gamemodules.GameModule | None,
           game: str = "", advanced: dict[str, Any] | None = None) -> dict[str, Any]:
    """The reply to `prompt`: the texts one after the other are the prompt, to the letter."""
    return view(cfg, draft(cfg, own, active, game, advanced or {}))


def view(cfg: Config, drafted: Drafted) -> dict[str, Any]:
    return {
        "game": drafted.module.id, "name": drafted.module.name,
        "parts": [{"from": source, "text": text} for source, text in drafted.setup.parts],
        "notes": len(drafted.listing.files) if drafted.listing else 0,
        "heard_by_others": shared_channels(cfg.tts),
        "warnings": drafted.warnings,
    }


def used(calls: tuple[ToolCall, ...]) -> tuple[list[dict[str, Any]], list[str]]:
    """The lookups that worked, and the notes that were opened."""
    lookups = [{"tool": c.name.rsplit("__", 1)[-1], "args": c.args} for c in calls
               if not c.name.startswith(_NOTES_PREFIX)]
    files = [str(c.args.get("file", "")) for c in calls
             if c.name == f"{_NOTES_PREFIX}read_note"]
    return lookups, list(dict.fromkeys(files))


class Trials:
    """Answers one typed question at a time, each in a `claude` session of its own."""

    def __init__(self) -> None:
        self._one = threading.Lock()
        self._stop = threading.Event()
        self.time_limit = TIME_LIMIT_S

    def stop(self) -> None:
        self._stop.set()

    def run(self, drafted: Callable[[], Drafted], question: str,
            left: Callable[[], bool] = lambda: False) -> dict[str, Any]:
        """The reply to `try`. `left` says whether whoever asked has gone."""
        question = question.strip()
        if not question:
            raise DraftError("empty text")
        if not self._one.acquire(blocking=False):
            raise DraftError("a question is already being tried")
        try:
            self._stop.clear()
            return self._run(drafted(), question, left)
        finally:
            self._one.release()

    def _run(self, drafted: Drafted, question: str, left: Callable[[], bool]) -> dict[str, Any]:
        started = time.monotonic()
        question = drafted.advanced.correct(question)
        backend = PersistentBackend(drafted.setup.backend)
        answer: list[str] = []
        ended: list[Any] = []  # the calls, or what went wrong

        def ask() -> None:
            try:
                for chunk in backend.ask(question):
                    if chunk.final and chunk.text.startswith("[backend error]"):
                        why = chunk.text.removeprefix("[backend error]").strip()
                        ended.append(DraftError(f"claude: {why or 'failed'}"))
                        return
                    if chunk.final and chunk.text == "[backend timeout]":
                        ended.append(DraftError("claude did not answer in time"))
                        return
                    answer.append(chunk.text)
                    if chunk.final:
                        ended.append(chunk.calls)
            except Exception as exc:  # noqa: BLE001 - shown in the window
                ended.append(DraftError(str(exc)))

        asker = threading.Thread(target=ask, name="try", daemon=True)
        asker.start()
        try:
            while asker.is_alive():
                asker.join(0.1)
                if not asker.is_alive():
                    break
                if self._stop.is_set() or left():
                    raise DraftError("cancelled")
                if time.monotonic() - started > self.time_limit:
                    raise DraftError(f"no answer within {self.time_limit:g} seconds")
        finally:
            backend.close()
        outcome = ended[0] if ended else DraftError("no answer")
        if isinstance(outcome, DraftError):
            raise outcome
        text = "".join(answer).strip()
        if not text:
            raise DraftError("no answer")
        lookups, files = used(outcome)
        return {"question": question, "answer": text, "lookups": lookups, "files": files,
                "seconds": round(time.monotonic() - started, 1), "warnings": drafted.warnings}
