"""The Advanced tab: what the player adds for one game, and a place to try it unsaved.

What is on screen is a draft of `[advanced.<game>]`. There is one per game, kept while the
window lives, so choosing another game on the Assistant tab loses nothing. `patch` is what
Save writes: only the settings that were changed, only for the games they were changed for.

A row of a word list with one side missing cannot be used and is not saved; it stays on
screen, marked, and counts as unsaved. Questions, the built-in prompt and the look through
the knowledge folder all run beside the Qt thread (`jobs`).
"""

from __future__ import annotations

import dataclasses
import os
import re
import stat
from collections import Counter
from collections.abc import Callable
from pathlib import Path
from typing import Any

from PyQt6 import QtCore, QtGui, QtWidgets

from .. import names, notes
from ..advanced import (BUILT_IN, MAX_HEARD_FIRST, MAX_INSTRUCTIONS, MAX_MISHEARS, MAX_PRONOUNCE,
                        MAX_WORDS, NOTES, PLAYER, SERVER, Advanced, within)
from ..config import Config
from ..engine_client import (EngineClient, EngineOffline, EngineUnsupported, NoEngine, PromptView,
                             Tried)
from ..gamemodules import GameModule
from . import theme
from .jobs import Jobs, explain
from .widgets import hint, later, row_of, say, sentence

Pair = tuple[str, str]

TITLES = {
    "instructions": "Your instructions",
    "mishears": "Words it mishears",
    "pronounce": "How to say things",
    "knowledge_dir": "Knowledge folder",
    "knowledge_for_squad": "Squad questions",
}
PARTS = {
    BUILT_IN: "Built in",
    SERVER: "Names from the current version of the game",
    PLAYER: "Added by you",
    NOTES: "About your knowledge folder",
}
OFFLINE = "gamehail is not running, so nobody can answer. Start it and try again."


def in_words(warning: str) -> str:
    """`knowledge_dir: the folder is not there`, as the engine says it, for a player."""
    key, _, why = warning.partition(": ")
    return f"{TITLES[key]}: {why}" if key in TITLES and why else warning


def spoken(text: str, table: dict[str, str]) -> str:
    """`tts.respell`, which this process cannot import: that module brings numpy."""
    if not table:
        return text
    words = "|".join(re.escape(k) for k in sorted(table, key=len, reverse=True))
    return re.sub(rf"(?<!\w)(?:{words})(?!\w)", lambda m: table[m.group(0)], text)


# -- the draft ---------------------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class Draft:
    """One game's settings as they are on screen."""

    instructions: str = ""
    mishears: tuple[Pair, ...] = ()
    pronounce: tuple[Pair, ...] = ()
    knowledge_dir: str = ""
    knowledge_for_squad: bool = False

    @classmethod
    def read(cls, table: dict[str, Any]) -> Draft:
        """From the table as written, which may hold anything."""
        def text(key: str) -> str:
            value = table.get(key, "")
            return value if isinstance(value, str) else ""

        def pairs(key: str) -> tuple[Pair, ...]:
            value = table.get(key, {})
            if not isinstance(value, dict):
                return ()
            return tuple((str(left), str(right)) for left, right in value.items())

        return cls(text("instructions"), pairs("mishears"), pairs("pronounce"),
                   text("knowledge_dir"), table.get("knowledge_for_squad") is True)

    def table(self) -> dict[str, Any]:
        """As it is written to the file and sent to the engine."""
        return {"instructions": self.instructions, "mishears": dict(usable(self.mishears, True)),
                "pronounce": dict(usable(self.pronounce, False)),
                "knowledge_dir": self.knowledge_dir,
                "knowledge_for_squad": self.knowledge_for_squad}

    def changed(self, other: Draft) -> list[str]:
        return [f.name for f in dataclasses.fields(self)
                if getattr(self, f.name) != getattr(other, f.name)]


def usable(pairs: tuple[Pair, ...], ignore_case: bool) -> tuple[Pair, ...]:
    """Without half-filled rows and all but the first of the same word."""
    return tuple(pair for pair, wrong in zip(pairs, faults(pairs, ignore_case))
                 if wrong not in ("half", "twice"))


def faults(pairs: tuple[Pair, ...] | list[Pair], ignore_case: bool) -> list[str]:
    """What is wrong with each row: "half", "twice", "long" or ""."""
    seen: set[str] = set()
    out = []
    for left, right in pairs:
        key = left.lower() if ignore_case else left
        if bool(left) != bool(right):
            out.append("half")
        elif left and key in seen:
            out.append("twice")
        else:
            out.append("long" if max(len(left), len(right)) > MAX_WORDS else "")
            if left:
                seen.add(key)
    return out


# -- the word lists ----------------------------------------------------------------


class PairRow(QtWidgets.QWidget):
    def __init__(self, titles: Pair, examples: Pair):
        super().__init__()
        self.edits = []
        for title, example in zip(titles, examples):
            edit = QtWidgets.QLineEdit()
            edit.setPlaceholderText(example)
            edit.setAccessibleName(title)
            edit.setMinimumWidth(60)
            self.edits.append(edit)
        self.left, self.right = self.edits
        self.arrow = hint("→")
        self.arrow.setWordWrap(False)
        self.remove = QtWidgets.QToolButton()
        self.remove.setText("×")
        font = self.remove.font()
        font.setPointSizeF(font.pointSizeF() * 1.25)
        self.remove.setFont(font)
        # As tall as the fields, or it would push the rows apart.
        self.remove.setSizePolicy(QtWidgets.QSizePolicy.Policy.Fixed,
                                  QtWidgets.QSizePolicy.Policy.Ignored)
        self.remove.setToolTip("Remove this row (Ctrl+Delete)")
        self.remove.setFocusPolicy(QtCore.Qt.FocusPolicy.StrongFocus)
        layout = QtWidgets.QHBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(theme.S)
        layout.addWidget(self.left, 1)
        layout.addWidget(self.arrow)
        layout.addWidget(self.right, 1)
        layout.addWidget(self.remove)

    def pair(self) -> Pair:
        left, right = (" ".join(edit.text().split()) for edit in self.edits)
        return left, right


class PairTable(QtWidgets.QWidget):
    """Rows of `this → that`. Enter goes on to the next field and makes a new row at the end,
    the arrow keys go up and down, Ctrl+Delete removes the row."""

    changed = QtCore.pyqtSignal()
    ROWS_SHOWN = 6

    def __init__(self, titles: Pair, examples: Pair, most: int, ignore_case: bool = False):
        super().__init__()
        self.titles, self.examples = titles, examples
        self.most, self.ignore_case = most, ignore_case
        self.rows: list[PairRow] = []
        self.extra_note: Callable[[list[Pair]], str] = lambda _pairs: ""

        self._over_arrow = QtWidgets.QWidget()
        self._headings = row_of(hint(titles[0]), self._over_arrow, hint(titles[1]))
        self._headings.setStretch(2, 1)
        self.area = QtWidgets.QScrollArea()
        self.area.setWidgetResizable(True)
        self.area.setFocusPolicy(QtCore.Qt.FocusPolicy.NoFocus)
        self.area.setHorizontalScrollBarPolicy(QtCore.Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.area.viewport().setAutoFillBackground(False)
        body = QtWidgets.QWidget()
        self._list = QtWidgets.QVBoxLayout(body)
        self._list.setContentsMargins(0, 0, 0, 0)
        self._list.setSpacing(theme.XS)
        self.area.setWidget(body)
        body.setAutoFillBackground(False)
        self.area.verticalScrollBar().rangeChanged.connect(self._fit_headings)
        self.add_button = QtWidgets.QPushButton("Add a row")
        self.add_button.clicked.connect(self.start_row)
        self.count = hint()
        self.count.setWordWrap(False)
        self.note = hint()

        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(theme.S)
        layout.addLayout(self._headings)
        layout.addWidget(self.area)
        layout.addWidget(self.note)
        layout.addLayout(row_of(self.add_button, self.count, stretch=None))
        layout.addStretch(1)
        self._judging = QtCore.QTimer(self, singleShot=True, interval=0)
        self._judging.timeout.connect(self._judge)
        self.set_pairs(())

    # -- contents ----------------------------------------------------------
    def pairs(self) -> tuple[Pair, ...]:
        """All rows that have something in them, the unusable ones included."""
        return tuple(pair for row in self.rows if any(pair := row.pair()))

    def set_pairs(self, pairs: tuple[Pair, ...]) -> None:
        self.setUpdatesEnabled(False)
        for row in self.rows:
            self._drop(row)
        self.rows = []
        for pair in pairs or (("", ""),):
            self._append(pair)
        self.setUpdatesEnabled(True)
        self._resize()
        self._judge()

    def _append(self, pair: Pair = ("", "")) -> PairRow:
        row = PairRow(self.titles, self.examples)
        for edit, text in zip(row.edits, pair):
            edit.setText(text)
            edit.setCursorPosition(0)
            edit.installEventFilter(self)
            edit.textEdited.connect(self._edited)
        row.remove.clicked.connect(lambda: self.remove(row))
        self._list.addWidget(row)
        row.show()  # at once: a hidden widget cannot take the focus
        # A new widget would come last in the window, after Save.
        chain = [self.rows[-1].remove if self.rows else self.add_button, *row.edits, row.remove]
        if not self.rows:  # after the button just now, only to get to its place in the chain
            chain.append(self.add_button)
        for before, after in zip(chain, chain[1:]):
            QtWidgets.QWidget.setTabOrder(before, after)
        self.rows.append(row)
        return row

    def _drop(self, row: PairRow) -> None:
        self._list.removeWidget(row)
        row.hide()
        row.deleteLater()

    def start_row(self) -> None:
        """Go to an empty row, a new one if need be."""
        empty = next((row for row in self.rows if not any(row.pair())), None)
        if empty is None:
            if len(self.rows) >= self.most:
                return
            empty = self._append()
            self._resize()
        self.focus(empty.left)
        self._judge()

    def remove(self, row: PairRow) -> None:
        index = self.rows.index(row)
        if len(self.rows) == 1:
            row.left.clear()
            row.right.clear()
        else:
            self.rows.remove(row)
        self.focus(self.rows[min(index, len(self.rows) - 1)].left)
        if row not in self.rows:
            self._drop(row)
        self._resize()
        self._edited()

    def _edited(self, *_args) -> None:
        self._judge()
        self.changed.emit()

    def focus(self, edit: QtWidgets.QLineEdit) -> None:
        edit.setFocus(QtCore.Qt.FocusReason.OtherFocusReason)
        # A new row has its place only after the layout has run.
        later(edit, 0, lambda: self._reveal(edit))

    def _reveal(self, edit: QtWidgets.QWidget) -> None:
        area = self.area
        while area is not None:
            area.ensureWidgetVisible(edit, 0, theme.S)
            area = area.parentWidget()
            while area is not None and not isinstance(area, QtWidgets.QScrollArea):
                area = area.parentWidget()

    # -- keys --------------------------------------------------------------
    def eventFilter(self, edit, event) -> bool:
        kind = event.type()
        if kind in (QtCore.QEvent.Type.FocusIn, QtCore.QEvent.Type.FocusOut):
            self._judging.start()
        elif kind == QtCore.QEvent.Type.KeyPress:
            for row in self.rows:
                if edit in row.edits:
                    return self._key(row, row.edits.index(edit), event)
        return super().eventFilter(edit, event)

    def _key(self, row: PairRow, side: int, event: QtGui.QKeyEvent) -> bool:
        keys, at = QtCore.Qt.Key, self.rows.index(row)
        if event.key() in (keys.Key_Return, keys.Key_Enter):
            if side == 0:
                self.focus(row.right)
            elif at + 1 < len(self.rows):
                self.focus(self.rows[at + 1].left)
            elif any(row.pair()):
                self.start_row()
        elif event.key() == keys.Key_Up and at > 0:
            self.focus(self.rows[at - 1].edits[side])
        elif event.key() == keys.Key_Down and at + 1 < len(self.rows):
            self.focus(self.rows[at + 1].edits[side])
        elif (event.key() == keys.Key_Delete
              and event.modifiers() & QtCore.Qt.KeyboardModifier.ControlModifier):
            self.remove(row)
        else:
            return False
        return True

    # -- what is wrong -----------------------------------------------------
    def _judge(self) -> None:
        """Mark rows that cannot be used, and say why. Not the one being typed in, which is
        half empty for a good reason."""
        pairs = [row.pair() for row in self.rows]
        wrong = faults(pairs, self.ignore_case)
        for index, row in enumerate(self.rows):
            if wrong[index] != "long" and any(edit.hasFocus() for edit in row.edits):
                wrong[index] = ""
            title = pairs[index][0] or pairs[index][1] or "empty row"
            row.remove.setAccessibleName(f"Remove {title}")
            for edit, text in zip(row.edits, pairs[index]):
                bad = {"half": not text, "long": len(text) > MAX_WORDS}.get(
                    wrong[index], bool(wrong[index]))
                if bool(edit.property("wrong")) != bad:
                    edit.setProperty("wrong", bad)
                    edit.style().unpolish(edit)
                    edit.style().polish(edit)
        filled = [pair for pair in pairs if any(pair)]
        said = []
        if halves := [left or right for (left, right), w in zip(pairs, wrong) if w == "half"]:
            said.append(f"{listed(halves)} {'needs' if len(halves) == 1 else 'need'} the other "
                        "side filled in to be used.")
        if twice := [left for (left, _), w in zip(pairs, wrong) if w == "twice"]:
            said.append(f"{listed(twice)} {'is' if len(twice) == 1 else 'are'} in the list "
                        "already; the first one counts.")
        if any(w == "long" for w in wrong):
            said.append(f"Keep each side under {MAX_WORDS + 1} letters, or the row is not used.")
        if len(filled) > self.most:
            said.append(f"Only the first {self.most} rows are used.")
        elif len(filled) == self.most:
            said.append("The list is full.")
        theme.tint(self.note, theme.AMBER if said else theme.QUIET)
        say(self.note, " ".join(said) or self.extra_note(filled))
        say(self.count, f"{len(filled)} rows" if len(self.rows) > self.ROWS_SHOWN else "")
        self.add_button.setEnabled(len(self.rows) < self.most)

    # -- size --------------------------------------------------------------
    def changeEvent(self, event) -> None:
        super().changeEvent(event)
        if event.type() in (QtCore.QEvent.Type.FontChange, QtCore.QEvent.Type.StyleChange):
            self._resize()

    def showEvent(self, event) -> None:
        super().showEvent(event)
        self._resize()  # the stylesheet is in force only now

    def _resize(self) -> None:
        if not self.rows:
            return
        self.rows[0].ensurePolished()
        height = max(self.rows[0].sizeHint().height(), self.rows[0].minimumSizeHint().height())
        shown = min(len(self.rows), self.ROWS_SHOWN)
        # Half a row more says that there is more.
        extra = height // 2 if len(self.rows) > shown else 0
        self.area.setFixedHeight(shown * (height + theme.XS) - theme.XS + extra)
        self._fit_headings()

    def _fit_headings(self, *_args) -> None:
        bar = self.area.verticalScrollBar()
        side = 0
        if self.rows:
            side = self.rows[0].remove.sizeHint().width() + theme.S
            self._over_arrow.setFixedWidth(self.rows[0].arrow.sizeHint().width())
        self._headings.setContentsMargins(
            0, 0, side + (bar.sizeHint().width() if bar.maximum() else 0), 0)


def listed(words: list[str], most: int = 2) -> str:
    """Up to two of them by name."""
    named = [f"“{w if len(w) <= 24 else w[:24] + '…'}”" for w in words[:most]]
    if more := len(words) - len(named):
        named.append(f"{more} more")
    return " and ".join([", ".join(named[:-1]), named[-1]] if len(named) > 1 else named)


# -- the knowledge folder ----------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class Folder:
    """What there is to say of a folder."""

    path: Path | None = None  # one that can be opened
    count: int = 0
    fault: str = ""
    skipped: str = ""


def look_into(text: str, work_dir: Path) -> Folder:
    """The files the assistant can use, by the engine's own rules, and why not the others."""
    folder = Advanced.parse({"knowledge_dir": text}).knowledge_dir
    if folder is None:
        return Folder(fault="That is not a full path. Start it with / or ~/")
    listing = notes.listing(folder)
    if not listing.root:
        return Folder(fault=f"{sentence(', '.join(listing.problems))}.")
    if within(listing.root, os.path.realpath(work_dir)):
        return Folder(folder, fault="gamehail keeps its own files there. Choose another folder.")
    if not listing.files and listing.problems and "left out" not in listing.problems[0]:
        return Folder(folder, fault=f"{sentence(listing.problems[0])}.")
    said = skipped(listing)
    if more := [p for p in listing.problems if "left out" not in p]:
        said = " ".join([said, *(f"{sentence(p)}." for p in more)]).strip()
    return Folder(folder, len(listing.files), skipped=said)


def skipped(listing: notes.Listing) -> str:
    """Why the other files in the folder are not used."""
    used, why, kinds = set(listing.files), Counter(), Counter()
    looked = 0
    for where, dirs, files in os.walk(listing.root):
        below = os.path.relpath(where, listing.root)
        prefix = "" if below == "." else below + "/"
        why["hidden"] += sum(d.startswith(".") for d in dirs)
        dirs[:] = sorted(d for d in dirs if not d.startswith("."))
        if prefix.count("/") >= notes.MAX_DEPTH and dirs:
            why["deep"] += len(dirs)
            dirs[:] = []
        for name in sorted(files):
            looked += 1
            suffix = name.rpartition(".")[2].lower() if "." in name else ""
            full = os.path.join(where, name)
            if prefix + name in used:
                continue
            if name.startswith("."):
                why["hidden"] += 1
            elif suffix not in notes.FORMATS:
                why["kind"] += 1
                kinds["." + suffix if suffix else "no ending"] += 1
            elif not _is_file_below(full, listing.root):
                why["elsewhere"] += 1
            elif _size(full) > notes.MAX_BYTES:
                why["large"] += 1
            else:
                why["other"] += 1
        if looked + sum(why.values()) > notes.MAX_ENTRIES:
            break
    said = []
    if why["kind"]:
        shown = [kind for kind, _ in kinds.most_common(3)]
        said.append(f"{why['kind']} not text ({', '.join(shown)}{'…' if len(kinds) > 3 else ''})")
    for key, words in (("large", f"over {notes.MAX_BYTES // 1024} KB"), ("hidden", "hidden"),
                       ("elsewhere", "a link to somewhere else"),
                       ("deep", f"more than {notes.MAX_DEPTH} folders deep")):
        if why[key]:
            said.append(f"{why[key]} {words}")
    if why["other"] and not any("more in the folder" in p for p in listing.problems):
        said.append(f"{why['other']} with an unusual name")
    return f"Skipped: {', '.join(said)}." if said else ""


def _is_file_below(path: str, root: str) -> bool:
    try:
        real = os.path.realpath(path, strict=True)
        return within(real, root) and stat.S_ISREG(os.stat(real).st_mode)
    except OSError:
        return False


def _size(path: str) -> int:
    try:
        return os.stat(path).st_size
    except OSError:
        return 0


def tidy(path: str) -> str:
    """With ~ for the home folder."""
    home = str(Path.home())
    return "~" + path[len(home):] if within(path, home) else path


# -- the tab -----------------------------------------------------------------------


class AdvancedTab(QtWidgets.QWidget):
    choose_game = QtCore.pyqtSignal()  # the player wants the Assistant tab

    def __init__(self, cfg: Config, engine: EngineClient, jobs: Jobs, parent=None):
        super().__init__(parent)
        self.cfg, self.engine, self._jobs = cfg, engine, jobs
        # For the folder, which needs no engine and must not wait for one.
        self._own_jobs = Jobs(NoEngine(cfg), self)
        self.module: GameModule | None = None
        self._names: dict[str, str] = {}
        self._saved: dict[str, Draft] = {}
        self._drafts: dict[str, Draft] = {}
        self._loading = False
        self._engine_state = "online" if engine.connected else "offline"

        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(0, theme.S, theme.XS, 0)
        layout.setSpacing(theme.M)
        layout.addLayout(self._heading())
        layout.addWidget(self._instructions_box())
        self._lists = QtWidgets.QBoxLayout(QtWidgets.QBoxLayout.Direction.TopToBottom)
        self._lists.setSpacing(theme.M)
        self._lists.addWidget(self._mishears_box(), 1)
        self._lists.addWidget(self._pronounce_box(), 1)
        layout.addLayout(self._lists)
        layout.addWidget(self._folder_box())
        layout.addWidget(self._try_box())
        layout.addWidget(self._prompt_box())
        layout.addStretch(1)
        self._explain_engine()

    # -- building ----------------------------------------------------------
    @staticmethod
    def _box(title: str, about: str) -> tuple[QtWidgets.QGroupBox, QtWidgets.QVBoxLayout]:
        box = QtWidgets.QGroupBox(title)
        layout = QtWidgets.QVBoxLayout(box)
        layout.setSpacing(theme.S)
        layout.addWidget(hint(about))
        return box, layout

    def _heading(self) -> QtWidgets.QLayout:
        self.title = QtWidgets.QLabel()
        self.title.setTextFormat(QtCore.Qt.TextFormat.PlainText)
        self.title.setWordWrap(True)
        self.about = hint()
        self.unsaved = hint()
        theme.tint(self.unsaved, theme.AMBER)
        self.change_game = QtWidgets.QPushButton("Change game")
        self.change_game.setToolTip("Goes to the Assistant tab, where the game is chosen.")
        self.change_game.clicked.connect(self.choose_game)
        words = QtWidgets.QVBoxLayout()
        words.setSpacing(theme.XS)
        for label in (self.title, self.about, self.unsaved):
            words.addWidget(label)
        row = QtWidgets.QHBoxLayout()
        row.setContentsMargins(theme.L, 0, theme.L, 0)
        row.setSpacing(theme.M)
        row.addLayout(words, 1)
        row.addWidget(self.change_game, 0, QtCore.Qt.AlignmentFlag.AlignTop)
        return row

    def _instructions_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(TITLES["instructions"], "What it should know about you, or do "
                                "differently, in your own words.")
        self.instructions = QtWidgets.QPlainTextEdit()
        self.instructions.setPlaceholderText(
            "I fly a Prospector and trade in Pyro.\nGive prices per SCU.")
        self.instructions.setAccessibleName(TITLES["instructions"])
        self.instructions.setTabChangesFocus(True)
        self._lines(self.instructions, 4)
        self.instructions.textChanged.connect(self._edited)
        self.instructions_note = hint()
        layout.addWidget(self.instructions)
        layout.addWidget(self.instructions_note)
        return box

    @staticmethod
    def _lines(edit: QtWidgets.QWidget, lines: int) -> None:
        edit.setFixedHeight(edit.fontMetrics().lineSpacing() * lines + 2 * theme.M)

    def _mishears_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(
            TITLES["mishears"], "Names it gets wrong when you speak. Only add words you never "
            "use otherwise: they are swapped every time.")
        self.mishears = PairTable(("It hears", "You mean"), ("Halsey", "Hull C"), MAX_MISHEARS,
                                  ignore_case=True)
        self.mishears.extra_note = self._heard_first
        self.mishears.changed.connect(self._edited)
        layout.addWidget(self.mishears, 1)
        return box

    @staticmethod
    def _heard_first(pairs: list[Pair]) -> str:
        meant = len({right for _, right in pairs})
        return "" if meant <= MAX_HEARD_FIRST else (
            f"It listens hardest for the first {MAX_HEARD_FIRST}, so keep the ones you say most "
            "at the top. The rest are put right afterwards.")

    def _pronounce_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(
            TITLES["pronounce"], "Spell a name the way the voice should say it. The text on "
            "screen stays as it is.")
        self.pronounce = PairTable(("Written", "Spoken"), ("Hull C", "Hull See"), MAX_PRONOUNCE)
        self.pronounce.changed.connect(self._edited)
        layout.addWidget(self.pronounce, 1)
        return box

    def _folder_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(
            TITLES["knowledge_dir"], "Your own notes as text files: org rules, trade routes, "
            "loadouts. It opens one when a question needs it, and changes nothing.")
        self.folder = QtWidgets.QLineEdit()
        self.folder.setAccessibleName(TITLES["knowledge_dir"])
        self.folder.textChanged.connect(self._folder_typed)
        self.pick = QtWidgets.QPushButton("Choose…")
        self.pick.clicked.connect(self._pick_folder)
        self.open_folder = QtWidgets.QPushButton("Open")
        self.open_folder.setToolTip("Shows the folder in your file manager.")
        self.open_folder.clicked.connect(self._open_folder)
        self.clear_folder = QtWidgets.QPushButton("Clear")
        self.clear_folder.setToolTip("Stops using the folder. The files stay where they are.")
        self.clear_folder.clicked.connect(self._clear_folder)
        layout.addLayout(row_of(self.folder, self.pick, self.open_folder, self.clear_folder))
        self.folder_note = QtWidgets.QLabel()
        self.folder_note.setWordWrap(True)
        self.folder_skipped = hint()
        layout.addWidget(self.folder_note)
        layout.addWidget(self.folder_skipped)
        self.for_squad = QtWidgets.QCheckBox("Use my notes when the squad hears the answer")
        self.for_squad.toggled.connect(self._edited)
        layout.addWidget(self.for_squad)
        self.squad_note = hint()
        layout.addWidget(self.squad_note)
        self._found = Folder()
        self._look = 0  # which look into the folder is the latest
        self._looking = QtCore.QTimer(self, singleShot=True, interval=300)
        self._looking.timeout.connect(self.look_again)
        return box

    def _try_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(
            "Try it", "Type a question to see how it answers with everything on this tab, saved "
            "or not. Nothing is spoken.")
        self.question = QtWidgets.QLineEdit()
        self.question.setPlaceholderText("What does a Halsey carry?")
        self.question.setAccessibleName("Question to try")
        self.question.textChanged.connect(self._show_try)
        self.question.returnPressed.connect(self.try_it)
        self.try_button = QtWidgets.QPushButton("Try")
        self.try_button.clicked.connect(self._try_or_cancel)
        width = max(self.try_button.fontMetrics().horizontalAdvance(t) for t in ("Try", "Cancel"))
        self.try_button.setMinimumWidth(width + 2 * theme.L + theme.XS)
        layout.addLayout(row_of(self.question, self.try_button))
        self.try_note = QtWidgets.QLabel()
        self.try_note.setWordWrap(True)
        self.try_note.hide()
        layout.addWidget(self.try_note)

        self.result = QtWidgets.QFrame()
        self.result.setObjectName("tried")
        inner = QtWidgets.QVBoxLayout(self.result)
        inner.setContentsMargins(theme.M, theme.M, theme.M, theme.M)
        inner.setSpacing(theme.S)
        self.asked, self.answer = hint(), QtWidgets.QLabel()
        self.answer.setWordWrap(True)
        self.answer.setAccessibleName("Answer")
        self.answer.setTextInteractionFlags(
            QtCore.Qt.TextInteractionFlag.TextSelectableByMouse
            | QtCore.Qt.TextInteractionFlag.TextSelectableByKeyboard)
        self.said, self.used = hint(), hint()
        for label in (self.asked, self.answer, self.said, self.used):
            label.setTextFormat(QtCore.Qt.TextFormat.PlainText)
            inner.addWidget(label)
        self.result.hide()
        layout.addWidget(self.result)

        self._trying = ""  # "", "asking" or "stopping"
        self._tried_with: tuple[GameModule | None, Draft] = (None, Draft())
        self._clock = QtCore.QElapsedTimer()
        self._second = QtCore.QTimer(self, interval=1000)
        self._second.timeout.connect(self._show_try)
        stop = QtGui.QShortcut(QtGui.QKeySequence(QtCore.Qt.Key.Key_Escape), box)
        stop.setContext(QtCore.Qt.ShortcutContext.WidgetWithChildrenShortcut)
        stop.activated.connect(self.stop_trying)
        return box

    def _prompt_box(self) -> QtWidgets.QGroupBox:
        box, layout = self._box(
            "Built-in prompt", "What it is told before every question. It cannot be edited, so "
            "that updates can improve it; what you add comes after it.")
        self.show_prompt = QtWidgets.QPushButton("Show")
        self.show_prompt.setCheckable(True)
        self.show_prompt.setAccessibleName("Show the built-in prompt")
        self.show_prompt.toggled.connect(self._toggle_prompt)
        self.copy_prompt = QtWidgets.QPushButton("Copy")
        self.copy_prompt.clicked.connect(self._copy_prompt)
        self.copy_prompt.hide()
        self.reset_button = QtWidgets.QPushButton("Clear my additions…")
        self.reset_button.setToolTip("Empties everything on this tab for this game. "
                                     "It asks first.")
        self.reset_button.clicked.connect(self._ask_reset)
        self.prompt = QtWidgets.QTextEdit()
        self.prompt.setReadOnly(True)
        self.prompt.setTabChangesFocus(True)
        self.prompt.setTextInteractionFlags(  # selectable without a mouse too
            QtCore.Qt.TextInteractionFlag.TextSelectableByMouse
            | QtCore.Qt.TextInteractionFlag.TextSelectableByKeyboard)
        self.prompt.setAccessibleName("Built-in prompt")
        self._lines(self.prompt, 14)
        self.prompt.hide()
        self.prompt_note = hint()
        row = row_of(self.show_prompt, self.copy_prompt, stretch=None)
        row.addWidget(self.reset_button)
        layout.addLayout(row)
        layout.addWidget(self.prompt_note)
        layout.addWidget(self.prompt)
        self._prompt_text = ""
        self._prompt_asked = 0
        self._prompting = QtCore.QTimer(self, singleShot=True, interval=500)
        self._prompting.timeout.connect(self._fetch_prompt)
        return box

    # -- fitting the window ------------------------------------------------
    def watch(self, viewport: QtWidgets.QWidget) -> None:
        """Put the two lists side by side while there is room. It goes by the window's width,
        as this page's own never drops below what its widgets need."""
        viewport.installEventFilter(self)

    def eventFilter(self, watched, event) -> bool:
        if event.type() == QtCore.QEvent.Type.Resize:
            wide = event.size().width() >= 95 * self.fontMetrics().averageCharWidth()
            direction = QtWidgets.QBoxLayout.Direction
            self._lists.setDirection(direction.LeftToRight if wide else direction.TopToBottom)
        return super().eventFilter(watched, event)

    # -- which game --------------------------------------------------------
    def show_game(self, module: GameModule | None, follows: bool) -> None:
        """`follows`: it is the running game's turn, not one the player has picked."""
        name = ""
        if module is not None:
            name = "general questions" if module.id == "generic" else module.name
            self._names[module.id] = name
        say(self.title, f"For {name}" if name else "No game is installed.")
        font = self.title.font()
        font.setWeight(QtGui.QFont.Weight.DemiBold)
        self.title.setFont(font)
        say(self.about, "" if module is None else
            "No game is running. Start one, or pick it on the Assistant tab, to set it up."
            if follows and module.id == "generic" else
            "Each game has its own settings here. This is the one that answers now." if follows else
            "Each game has its own settings here. This is the one picked on the Assistant tab.")
        before = self.module.id if self.module else None
        now = module.id if module else None
        if before != now:
            self._capture()
            self.stop_trying()
            self.module = module
            self._load()
        self.module = module
        for box in self.findChildren(QtWidgets.QGroupBox):
            box.setEnabled(module is not None)

    def _load(self) -> None:
        game = self.module.id if self.module else ""
        first = game not in self._saved
        draft = Draft.read(self.cfg.advanced.get(game, {})) if first else self._drafts[game]
        self._put(draft)
        if first and game:  # as the widgets give it back, or nothing would ever compare equal
            self._saved[game] = self._drafts[game] = self._on_screen()
        self.folder.setPlaceholderText(f"~/notes/{game or 'game'}")
        self.result.hide()
        self._say_try("")
        self._refresh()
        self.look_again()

    def _put(self, draft: Draft) -> None:
        self._loading = True
        self.instructions.setPlainText(draft.instructions)
        self.mishears.set_pairs(draft.mishears)
        self.pronounce.set_pairs(draft.pronounce)
        self.folder.setText(draft.knowledge_dir)
        self.folder.setCursorPosition(0)
        self.for_squad.setChecked(draft.knowledge_for_squad)
        self._loading = False

    def _on_screen(self) -> Draft:
        return Draft(self.instructions.toPlainText(), self.mishears.pairs(),
                     self.pronounce.pairs(), self.folder.text().strip(),
                     self.for_squad.isChecked())

    def _capture(self) -> None:
        if self.module is not None:
            self._drafts[self.module.id] = self._on_screen()

    def draft(self) -> Draft:
        self._capture()
        return self._drafts[self.module.id] if self.module else Draft()

    # -- edits and saving --------------------------------------------------
    def _edited(self, *_args) -> None:
        if not self._loading:
            self._refresh()

    def _refresh(self) -> None:
        """Everything on the tab that follows from what was typed."""
        draft = self.draft()
        length = len(draft.instructions.strip())
        over = length > MAX_INSTRUCTIONS
        theme.tint(self.instructions_note, theme.AMBER if over else theme.QUIET)
        say(self.instructions_note,
            f"Too long: only the first {MAX_INSTRUCTIONS:,} of {length:,} characters are used."
            if over else f"{length:,} of {MAX_INSTRUCTIONS:,} characters"
            if length > MAX_INSTRUCTIONS * 0.75 else "")
        self.for_squad.setEnabled(bool(draft.knowledge_dir))
        self.clear_folder.setEnabled(bool(draft.knowledge_dir))
        say(self.squad_note,
            "On: anything in the notes can be read out to everyone on voice chat."
            if draft.knowledge_for_squad else
            "Off: an answer that others can hear never comes from your notes.")
        self.reset_button.setEnabled(draft != Draft())
        game = self.module.id if self.module else ""
        others = [self._names.get(g, g) for g in self.unsaved_games() if g != game]
        here = game in self.unsaved_games()
        say(self.unsaved, " ".join(filter(None, (
            "Not saved yet." if here else "",
            f"Also not saved yet: {', '.join(others)}." if others and here else
            f"Not saved yet: your changes for {', '.join(others)}. Save keeps them."
            if others else ""))))
        if self.show_prompt.isChecked():
            self._prompting.start()

    def unsaved_games(self) -> list[str]:
        self._capture()
        return [game for game, draft in self._drafts.items() if draft != self._saved[game]]

    def unfinished(self) -> int:
        """How many changed rows would not be saved: half filled, or there already."""
        return sum(len(rows) - len(usable(rows, ignore_case))
                   for game in self.unsaved_games()
                   for rows, before, ignore_case in (
                       (self._drafts[game].mishears, self._saved[game].mishears, True),
                       (self._drafts[game].pronounce, self._saved[game].pronounce, False))
                   if rows != before)

    def patch(self) -> dict[str, dict[str, Any]]:
        """`{game: {setting: value}}` of what was changed, for `config.save_patch`."""
        out = {}
        for game in self.unsaved_games():
            draft = self._drafts[game]
            table = draft.table()
            out[game] = {key: table[key] for key in draft.changed(self._saved[game])}
        return out

    def saved(self) -> None:
        """`patch` is in the file now. What it left out is still unsaved."""
        for game in self.unsaved_games():
            draft = self._drafts[game]
            self._saved[game] = dataclasses.replace(
                draft, mishears=usable(draft.mishears, True),
                pronounce=usable(draft.pronounce, False))
        self._refresh()

    def _ask_reset(self) -> None:
        name = self._names.get(self.module.id, "") if self.module else ""
        box = QtWidgets.QMessageBox(self.window())
        box.setIcon(QtWidgets.QMessageBox.Icon.Question)
        box.setWindowTitle("Clear my additions")
        box.setText(f"Clear everything you added for {name}?")
        box.setInformativeText("Your instructions, both word lists and the folder setting are "
                               "emptied. The files in the folder stay, and so do other games.\n\n"
                               "Nothing changes until you press Save.")
        clear = box.addButton("Clear", QtWidgets.QMessageBox.ButtonRole.AcceptRole)
        keep = box.addButton("Keep them", QtWidgets.QMessageBox.ButtonRole.RejectRole)
        box.setDefaultButton(keep)
        box.setEscapeButton(keep)
        box.exec()
        cleared = box.clickedButton() is clear
        box.deleteLater()
        if cleared:
            self.reset()

    def reset(self) -> None:
        self._put(Draft())
        self.look_again()
        self._edited()

    # -- the folder --------------------------------------------------------
    def _folder_typed(self, *_args) -> None:
        if not self._loading:
            self._looking.start()
            self._edited()

    def _pick_folder(self) -> None:
        start = self._found.path or Path.home()
        chosen = QtWidgets.QFileDialog.getExistingDirectory(self, "Choose your notes folder",
                                                            str(start))
        if chosen:
            self.folder.setText(tidy(chosen))
            self.look_again()

    def _clear_folder(self) -> None:
        self.folder.clear()
        self.folder.setFocus()  # this button is off now
        self.look_again()

    def _open_folder(self) -> None:
        if self._found.path is not None:
            QtGui.QDesktopServices.openUrl(QtCore.QUrl.fromLocalFile(str(self._found.path)))

    def look_again(self) -> None:
        """Count the files, on a thread: a network drive can take its time."""
        self._looking.stop()
        self._look += 1
        look, text = self._look, self.folder.text().strip()
        if not text:
            self._show_folder(look, Folder())
            return
        if self._found.path is None and not self.folder_note.text():
            theme.tint(self.folder_note, theme.QUIET)
            say(self.folder_note, "Looking…")
        self._own_jobs.spawn(lambda: look_into(text, self.cfg.work_dir),
                             lambda found: self._show_folder(look, found),
                             lambda exc: self._show_folder(look, Folder(
                                 fault=f"{sentence(explain(exc))}.")))

    def _show_folder(self, look: int, found: Folder) -> None:
        if look != self._look:
            return
        self._found = found
        self.open_folder.setEnabled(found.path is not None)
        if not self.folder.text().strip():
            text, colour = "", theme.QUIET
        elif found.fault:
            text, colour = found.fault, theme.RED
        elif found.count:
            text = f"It can use {found.count} file{'s' * (found.count != 1)}."
            colour = theme.TEXT
        else:
            text = "No files it can use yet. It reads text, such as .txt, .md and .csv."
            colour = theme.AMBER
        theme.tint(self.folder_note, colour)
        say(self.folder_note, text)
        say(self.folder_skipped, found.skipped)

    # -- the engine --------------------------------------------------------
    def set_engine(self, state: str) -> None:
        """`online`, `offline`, `stalled` or `incompatible`, as in the `engine` event."""
        self._engine_state = state
        self._explain_engine()
        if self.show_prompt.isChecked():
            self._fetch_prompt()

    def _why_not(self) -> str:
        """Why no question can be tried right now."""
        if self.engine.in_process or self.engine.connected:
            return ""
        return {
            "incompatible": "The other gamehail engine (gamehail run) is running. Questions can "
                            "be tried in the settings of its own tray icon.",
            "stalled": "gamehail is running but does not answer. Try again in a moment, or "
                       "restart it.",
        }.get(self._engine_state, OFFLINE)

    def _explain_engine(self) -> None:
        if not self._trying:
            if why := self._why_not():
                self._say_try(why, theme.AMBER)
            elif isinstance(self.engine, NoEngine):
                self._say_try("This window is not connected to gamehail, so it asks Claude "
                              "by itself.")
            else:
                self._say_try("")
        self._show_try()

    # -- trying ------------------------------------------------------------
    def _say_try(self, text: str, colour: str = theme.QUIET) -> None:
        theme.tint(self.try_note, colour)
        say(self.try_note, text)

    def _show_try(self, *_args) -> None:
        self.try_button.setText("Cancel" if self._trying else "Try")
        self.try_button.setEnabled(bool(self._trying) or (
            bool(self.question.text().strip()) and not self._why_not()))
        if self._trying == "asking":
            seconds = round(self._clock.elapsed() / 1000)
            self._say_try(f"Thinking… {seconds} s" if seconds >= 2 else "Thinking…", theme.AMBER)
        elif self._trying:
            self._say_try("Stopping…", theme.AMBER)

    def _try_or_cancel(self) -> None:
        if self._trying:
            self.stop_trying()
        else:
            self.try_it()

    def try_it(self) -> None:
        question = self.question.text().strip()
        if self._trying or not question or self.module is None or self._why_not():
            return
        module, draft = self.module, self.draft()
        self._tried_with = module, draft
        self._trying = "asking"
        self.result.hide()
        self._clock.start()
        self._second.start()
        self._show_try()
        table = draft.table()
        self._jobs.spawn(lambda: self.engine.try_question(question, module.id, table),
                         lambda tried: self._tried(question, tried), self._not_tried)

    def stop_trying(self) -> None:
        if self._trying == "asking":
            self._trying = "stopping"
            self._show_try()
            self._keep_stopping()

    def _keep_stopping(self) -> None:
        """The first `stop` can overtake the question, and then does nothing."""
        if self._trying == "stopping":
            def again(*_args) -> None:
                later(self, 400, self._keep_stopping)

            self._jobs.spawn(self.engine.stop_trying, again, again)

    def _over(self) -> bool:
        """The question is done with. True if its answer is still wanted."""
        wanted = self._trying == "asking"
        self._trying = ""
        self._second.stop()
        self._explain_engine()
        return wanted

    def _tried(self, question: str, tried: Tried) -> None:
        if not self._over():
            self._say_try("Cancelled.")
            return
        module, draft = self._tried_with
        say(self.asked, f"Understood as: {tried.question}" if tried.question != question else "")
        self.answer.setText(tried.answer)
        table = {**names.extend(module, names.load(module.id)).pronounce,
                 **draft.table()["pronounce"]}
        aloud = spoken(tried.answer, table)
        say(self.said, f"Spoken as: {aloud}" if aloud != tried.answer else "")
        looked_up = list(dict.fromkeys(lookup_words(c.tool, c.args) for c in tried.lookups))
        used = [f"Looked up: {', '.join(looked_up)}" if looked_up else "Looked nothing up"]
        if tried.files:
            used.append(f"Notes used: {', '.join(tried.files)}")
        used.append(f"Took {tried.seconds:.1f} s")
        say(self.used, "\n".join(used))
        self.result.show()
        self._reveal(self.result)

    def _not_tried(self, exc: Exception) -> None:
        if not self._over() or str(exc) == "cancelled":
            self._say_try("Cancelled.")
            return
        if isinstance(exc, EngineUnsupported):
            text = "The gamehail that is running cannot try questions yet. Update and restart it."
        elif isinstance(exc, EngineOffline):
            text = self._why_not() or f"{sentence(explain(exc))}. Try again in a moment."
        elif "already being tried" in str(exc):
            text = "Another question is still being tried. Wait a moment and try again."
        elif str(exc).startswith("claude: "):
            text = f"Claude could not answer: {str(exc).removeprefix('claude: ').rstrip('.')}."
        else:
            text = f"{sentence(explain(exc)).rstrip('.')}."
        self._say_try(text, theme.RED)
        self._reveal(self.try_note)

    def _reveal(self, widget: QtWidgets.QWidget) -> None:
        area = self.parentWidget() and self.parentWidget().parentWidget()
        if isinstance(area, QtWidgets.QScrollArea):
            later(widget, 0, lambda: area.ensureWidgetVisible(widget, 0, theme.L))

    # -- the prompt --------------------------------------------------------
    def _toggle_prompt(self, shown: bool) -> None:
        self.show_prompt.setText("Hide" if shown else "Show")
        self.show_prompt.setAccessibleName(f"{self.show_prompt.text()} the built-in prompt")
        self.copy_prompt.setVisible(shown)
        self.prompt.setVisible(shown)
        if shown:
            self._fetch_prompt()
            self._reveal(self.prompt)
        else:
            self._prompting.stop()
            say(self.prompt_note, "")

    def _fetch_prompt(self) -> None:
        self._prompting.stop()
        if self.module is None:
            return
        self._prompt_asked += 1
        asked, module, table = self._prompt_asked, self.module, self.draft().table()
        if self._why_not():
            self._show_prompt(asked, module, None)
            return
        self._jobs.spawn(lambda: self.engine.prompt(module.id, table),
                         lambda view: self._show_prompt(asked, module, view),
                         lambda _exc: self._show_prompt(asked, module, None))

    def _show_prompt(self, asked: int, module: GameModule, view: PromptView | None) -> None:
        """Without an engine to ask, what the game's own file says."""
        if asked != self._prompt_asked:
            return
        parts = [(p.source, p.text) for p in view.parts] if view else [
            (BUILT_IN, module.system_prompt)]
        say(self.prompt_note, "" if view else
            "Only the built-in part: what you add is shown here while gamehail is running.")
        self._prompt_text = "".join(text for _, text in parts)
        bar = self.prompt.verticalScrollBar()
        at = bar.value()
        self.prompt.clear()
        cursor = self.prompt.textCursor()
        heading, plain = QtGui.QTextCharFormat(), QtGui.QTextCharFormat()
        heading.setForeground(QtGui.QColor(theme.ACCENT))
        heading.setFontWeight(QtGui.QFont.Weight.DemiBold)
        plain.setForeground(QtGui.QColor(theme.TEXT))
        for index, (source, text) in enumerate(parts):
            cursor.insertText("\n\n" * bool(index) + PARTS.get(source, source) + "\n", heading)
            cursor.insertText(text.strip(), plain)
        cursor.movePosition(QtGui.QTextCursor.MoveOperation.Start)
        self.prompt.setTextCursor(cursor)  # it has gone along to the end, and is scrolled to
        bar.setValue(at)

    def _copy_prompt(self) -> None:
        QtWidgets.QApplication.clipboard().setText(self._prompt_text)
        self.copy_prompt.setText("Copied")
        later(self.copy_prompt, 1500, lambda: self.copy_prompt.setText("Copy"))


def lookup_words(tool: str, args: dict[str, Any]) -> str:
    """`uex_commodity_prices`, {"name": "laranite"} -> "commodity prices (laranite)"."""
    name = tool.removeprefix("uex_").replace("_", " ")
    about = ", ".join(str(v) for v in args.values() if isinstance(v, str | int | float)
                      and not isinstance(v, bool) and str(v))
    return f"{name} ({about if len(about) <= 60 else about[:60] + '…'})" if about else name
