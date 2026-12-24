"""Backend protocol shared by the headless and persistent Claude Code drivers."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterator, Protocol, runtime_checkable


@dataclass(frozen=True)
class ToolCall:
    """One MCP lookup that worked: full tool name, arguments, result text."""

    name: str
    args: dict[str, Any] = field(default_factory=dict)
    result: str = ""


@dataclass
class Chunk:
    """One piece of a streamed answer."""

    text: str
    final: bool = False
    # On the final chunk: the turn's successful MCP calls, oldest first.
    calls: tuple[ToolCall, ...] = ()


@runtime_checkable
class Backend(Protocol):
    def ask(self, prompt: str, images: list[Path] | None = None) -> Iterator[Chunk]:
        """Yield answer chunks as they arrive. Last chunk has final=True."""
        ...

    def reset(self) -> None:
        """Drop conversation state (new context)."""
        ...

    def close(self) -> None:
        ...
