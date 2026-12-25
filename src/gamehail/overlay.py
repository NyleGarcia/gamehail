"""Frameless always-on-top answer overlay (Qt).

Wayland gives no reliable client-side "stay on top", so the window is marked as a
tooltip-type surface and KWin is asked to keep it above via a window rule (see
scripts/install-kwin-rule.sh). The game must run in borderless-window mode for any
overlay to be visible on top of it.

Moving it: drag the overlay with the left mouse button (tray -> "Move overlay…" shows
it for long enough to grab). A Wayland client can neither place its own window nor
read where it ended up, so the drag is handed to the compositor (startSystemMove) and
the same KWin rule is what remembers the spot between shows and restarts. On X11 the
position is remembered here instead, for the life of the process.

The overlay repaints only when an event changes it, so it costs no CPU while an answer is
up or nothing is. Two things move, and only while they mean something: the microphone
level while listening, and a seconds count once an answer has been awaited for a while.
"""

from __future__ import annotations

import json
import logging
import math
import re
import time
from collections import deque
from collections.abc import Callable

from PyQt6 import QtCore, QtGui, QtWidgets

from .config import OverlayConfig
from .ui import theme
from .ui.infocard import InfoCard
from .ui.kwinplace import Keeper

log = logging.getLogger(__name__)

# Shown if a question never gets its closing event (the backend's own timeout is 120s).
STALL_S = 180

# The level meter. Under -80 dB is a muted or dead device: a working microphone in a quiet
# room idles 20 dB or so above it. A noise gate cuts to nothing too, though, so there has to
# be time to think before speaking, and one voice proves the microphone for that recording.
METER_MS = 45
DROPPED_MS = 2500  # how long the move box stays after it has been dropped
BOTH_MS = 12_000  # and with a card to be placed too
SILENT_LEVEL = 0.0001
SILENT_S = 2.5
VOICE_LEVEL = 0.01  # under this the pipeline asks "wrong input device?"
OPENING_S = 2.5  # how long a microphone may take to deliver anything at all

# Quick answers come without a clock.
WAIT_SHOWN_S = 2

# "listening (answer goes to the squad)" -> the note kept beside the question.
TAGS = {
    "answer goes to the squad": "to squad",
    "screenshot captured": "with screenshot",
}


def split_notice(text: str) -> tuple[str, str]:
    """"heard nothing (mic level 0.00)" -> ("Heard nothing", "Mic level 0.00")."""
    match = re.match(r"^([^:(]{3,40}?)(?::\s+(.+)|\s*\((.+)\))$", text.strip(), re.S)
    head, detail = (match[1], match[2] or match[3]) if match else (text.strip(), "")
    return head[:1].upper() + head[1:], detail[:1].upper() + detail[1:]


def backend_failure(text: str) -> str | None:
    """The readable form of an answer that is really the backend reporting a failure."""
    if text.strip() == "no answer":
        return "No answer came back."
    match = re.match(r"^\s*\[(backend [a-z]+)\]\s*(.*)$", text, re.S)
    if not match:
        return None
    return match[1].capitalize() + (f": {match[2].strip()}" if match[2].strip() else "")


def draw_glyph(p: QtGui.QPainter, state: str, rect: QtCore.QRectF, colour: str,
               behind: str = theme.PANEL) -> None:
    """The shape for a state, in `rect`. Shape and colour both say which one it is.

    Drawn, so no icon theme or font is needed. `behind` is what shows through the gaps.
    """
    p.save()
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
    p.translate(rect.topLeft())
    p.scale(rect.width() / 16, rect.height() / 16)
    rect, point = QtCore.QRectF, QtCore.QPointF
    solid = QtCore.Qt.PenStyle.SolidLine
    cap, join = QtCore.Qt.PenCapStyle.RoundCap, QtCore.Qt.PenJoinStyle.RoundJoin
    pen = QtGui.QPen(QtGui.QColor(colour), 1.8, solid, cap, join)
    gap = QtGui.QPen(QtGui.QColor(behind), 1.8, solid, cap, join)
    p.setBrush(QtGui.QColor(colour))
    p.setPen(QtCore.Qt.PenStyle.NoPen)
    if state in ("listening", "silent"):  # microphone, struck through without sound
        p.drawRoundedRect(rect(5, 0.5, 6, 9.5), 3, 3)
        p.setPen(pen)
        p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
        p.drawArc(rect(2.5, 2.5, 11, 10.5), 180 * 16, 180 * 16)
        p.drawLine(point(8, 13), point(8, 15))
        if state == "silent":
            gap.setWidthF(4.6)
            p.setPen(gap)
            p.drawLine(point(2, 1.5), point(14, 14.5))
            p.setPen(pen)
            p.drawLine(point(2, 1.5), point(14, 14.5))
    elif state == "transcribing":  # sound bars
        for x, h in ((1, 5), (4.8, 12), (8.6, 8), (12.4, 4)):
            p.drawRoundedRect(rect(x, 8 - h / 2, 2.4, h), 1.2, 1.2)
    elif state == "thinking":  # ellipsis
        for x in (2.2, 8, 13.8):
            p.drawEllipse(point(x, 8), 1.9, 1.9)
    elif state == "error":  # warning triangle
        p.setPen(pen)
        p.drawPolygon(QtGui.QPolygonF([point(8, 2), point(14.6, 13.8), point(1.4, 13.8)]))
        p.setPen(gap)
        p.drawLine(point(8, 6.4), point(8, 9.4))
        p.drawPoint(point(8, 12))
    elif state == "pinned":  # push pin
        p.drawRoundedRect(rect(4, 0.8, 8, 2.2), 1, 1)
        p.drawRect(rect(5.6, 2.5, 4.8, 5))
        p.drawRoundedRect(rect(2.6, 7, 10.8, 2.4), 1.2, 1.2)
        p.setPen(pen)
        p.drawLine(point(8, 9.5), point(8, 15))
    elif state == "move":  # four-way arrow
        p.setPen(pen)
        p.drawLine(point(8, 1.5), point(8, 14.5))
        p.drawLine(point(1.5, 8), point(14.5, 8))
        for tip, a, b in (((8, 1), (6, 3), (10, 3)), ((8, 15), (6, 13), (10, 13)),
                          ((1, 8), (3, 6), (3, 10)), ((15, 8), (13, 6), (13, 10))):
            p.drawPolyline(QtGui.QPolygonF([point(*a), point(*tip), point(*b)]))
    else:  # answer: speech bubble
        p.drawRoundedRect(rect(1, 1.5, 14, 10), 2.6, 2.6)
        p.drawPolygon(QtGui.QPolygonF([point(4, 11), point(9, 11), point(4, 15)]))
    p.restore()


class StateGlyph(QtWidgets.QWidget):
    def __init__(self, parent=None):
        super().__init__(parent)
        self.state = "answer"

    def set_state(self, state: str) -> None:
        self.state = state
        self.update()

    def paintEvent(self, _event) -> None:
        p = QtGui.QPainter(self)
        draw_glyph(p, self.state, QtCore.QRectF(self.rect()), theme.STATES[self.state])
        p.end()


class LevelBars(QtWidgets.QWidget):
    """The last second or so of microphone level, newest on the right."""

    COUNT, BAR, STEP = 22, 3, 5
    FLOOR_DB, FULL_DB = -52, -8  # a whisper just moves it, normal speech fills it

    def __init__(self, parent=None):
        super().__init__(parent)
        self.levels: deque[float] = deque(maxlen=self.COUNT)
        self.clear()

    def clear(self) -> None:
        self.levels.extend([0.0] * self.COUNT)
        self.update()

    def push(self, level: float) -> None:
        """Add a reading, 0..1 as recorded; the bars show it in decibels."""
        db = 20 * math.log10(level) if level > 0 else self.FLOOR_DB
        height = (db - self.FLOOR_DB) / (self.FULL_DB - self.FLOOR_DB)
        self.levels.append(min(1.0, max(0.0, height)))
        self.update()

    def paintEvent(self, _event) -> None:
        p = QtGui.QPainter(self)
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
        p.setPen(QtCore.Qt.PenStyle.NoPen)
        p.setBrush(QtGui.QColor(theme.STATES["listening"]))
        shown = min(self.COUNT, (self.width() + self.STEP - self.BAR) // self.STEP)
        for index, level in enumerate(list(self.levels)[self.COUNT - shown:]):
            height = self.BAR + level * (self.height() - self.BAR)
            p.drawRoundedRect(QtCore.QRectF(index * self.STEP, (self.height() - height) / 2,
                                            self.BAR, height), 1.5, 1.5)
        p.end()


class Panel(QtWidgets.QFrame):
    """The box itself: glyph, question or state, answer.

    Laid out by hand rather than by a QLayout. A layout computes a word-wrapped label's
    height at its preferred width instead of the width it is given, and only after the
    next event-loop pass, which left the window one text behind: clipped, or mostly
    empty. `fit` measures the text at the real width and is right immediately.
    """

    PAD_X, PAD_Y, GAP = 14, 11, 5
    ORBIT = 58  # how far along the top edge its satellite sits

    def __init__(self, cfg: OverlayConfig, parent=None):
        super().__init__(parent)
        self.cfg = cfg
        self.state = "answer"
        self.strong_title = False
        self._title = self._body = ""
        self._title_lines = 2

        self.glyph = StateGlyph(self)
        self.title = QtWidgets.QLabel(self)
        self.tag = QtWidgets.QLabel(self)
        self.body = QtWidgets.QLabel(self)
        self.readout = QtWidgets.QLabel(self)  # seconds waited, beside "Thinking…"
        self.bars = LevelBars(self)
        self.metered = False  # whether there is a microphone level to show
        for label in (self.title, self.tag, self.body, self.readout):
            # Never rich text: a "<" in an answer is a "<".
            label.setTextFormat(QtCore.Qt.TextFormat.PlainText)
            label.setTextInteractionFlags(QtCore.Qt.TextInteractionFlag.NoTextInteraction)
            label.setAlignment(QtCore.Qt.AlignmentFlag.AlignLeft
                               | QtCore.Qt.AlignmentFlag.AlignTop)
        self.title.setWordWrap(True)
        self.body.setWordWrap(True)

    def set_content(self, state: str, title: str = "", body: str = "", tag: str = "",
                    strong_title: bool = False, title_lines: int = 2) -> None:
        """`strong_title` is for a state name; a question is set quieter than its answer."""
        self.state = state
        self.strong_title = strong_title
        self._title, self._body = title, body
        self._title_lines = title_lines
        self.tag.setText(tag)
        self.readout.setText("")
        self.glyph.set_state(state)
        self.update()

    def _style(self, label: QtWidgets.QLabel, px: int, colour: str, bold: bool = False):
        font = QtGui.QFont(QtWidgets.QApplication.font())
        theme.tabular(font).setPixelSize(px)
        font.setWeight(QtGui.QFont.Weight.DemiBold if bold else QtGui.QFont.Weight.Normal)
        label.setFont(font)
        theme.tint(label, colour)

    @staticmethod
    def _height_of(label: QtWidgets.QLabel, lines: int) -> int:
        """The height `label` needs for that many lines. Changes its text.

        Asked of the label itself: at some sizes it needs a pixel per line more than its
        font metrics say, and a limit made from those would cost a whole line.
        """
        label.setText("\n".join(["X"] * lines))
        return label.heightForWidth(1 << 14)

    @staticmethod
    def _set_fitted(label: QtWidgets.QLabel, text: str, width: int, max_height: int) -> int:
        """Set `text`, cut at a word with an ellipsis if it is too tall. Returns the height."""
        label.setText(text)
        height = label.heightForWidth(width)
        if height <= max_height:
            return height
        words = text.split()
        low, high = 0, len(words)
        while low < high:
            mid = (low + high + 1) // 2
            label.setText(" ".join(words[:mid]) + "…")
            if label.heightForWidth(width) <= max_height:
                low = mid
            else:
                high = mid - 1
        label.setText(" ".join(words[:low]) + "…")
        return min(max_height, label.heightForWidth(width))

    def fit(self, width: int, max_height: int = 1 << 20) -> int:
        """Lay everything out for `width` and return the height that takes."""
        size = self.cfg.font_size
        small = max(theme.OVERLAY_LABEL_MIN, size - theme.OVERLAY_LABEL_STEP)
        accent = theme.STATES[self.state]
        self._style(self.title, size if self.strong_title else small,
                    accent if self.strong_title else theme.QUIET, self.strong_title)
        self._style(self.tag, small, accent)
        self._style(self.body, size, accent if self.state == "thinking" else theme.TEXT)

        glyph = size
        left = self.PAD_X + glyph + 9
        right = width - self.PAD_X
        y = self.PAD_Y
        first_line = self.body.fontMetrics().height()

        self.title.setVisible(bool(self._title))
        self.tag.setVisible(bool(self.tag.text()))
        tag_width = self.tag.sizeHint().width() if self.tag.text() else 0
        if self._title or tag_width:
            line = self.title.fontMetrics()
            title_width = right - left - (tag_width + 12 if tag_width else 0)
            title_height = line.height()
            if self._title:
                title_height = self._set_fitted(
                    self.title, self._title, title_width,
                    self._height_of(self.title, self._title_lines))
            else:
                self.title.setText("")
            self.title.setGeometry(left, y, title_width, title_height)
            # The tag may be set smaller than the title: line up the baselines.
            self.tag.setGeometry(
                right - tag_width, y + line.ascent() - self.tag.fontMetrics().ascent(),
                tag_width, self.tag.sizeHint().height())
            first_line = line.height()
            y += title_height
        else:
            self.title.setText("")

        self.glyph.setGeometry(self.PAD_X, self.PAD_Y + (first_line - glyph) // 2,
                               glyph, glyph)
        self.body.setVisible(bool(self._body))
        if self._body:
            if y > self.PAD_Y:
                y += self.GAP
            room = max(self._height_of(self.body, 1), max_height - y - self.PAD_Y)
            height = self._set_fitted(self.body, self._body, right - left, room)
            self.body.setGeometry(left, y, right - left, height)
            y += height
        else:
            self.body.setText("")
        self._place_bars(right - (tag_width + 12 if tag_width else 0))
        self._place_readout(right)
        return y + self.PAD_Y

    def _place_bars(self, right: int) -> None:
        """Beside "Listening", in what room the line has: the box never grows for them."""
        title = self.title.geometry()
        x = title.x() + self.title.fontMetrics().horizontalAdvance(self.title.text()) + 14
        width = min(right - x, LevelBars.COUNT * LevelBars.STEP)
        shown = self.metered and self.state == "listening" and width >= 5 * LevelBars.STEP
        self.bars.setVisible(shown)
        if shown:
            self.bars.setGeometry(x, title.y() + 1, width, title.height() - 2)

    def _place_readout(self, right: int) -> None:
        self.readout.setVisible(bool(self.readout.text()))
        if not self.readout.text():
            return
        beside = self.title if self.strong_title else self.body
        self._style(self.readout, beside.font().pixelSize(), theme.QUIET)
        x = beside.x() + beside.fontMetrics().horizontalAdvance(beside.text()) + 10
        self.readout.setGeometry(x, beside.y(), max(0, right - x),
                                 self.readout.fontMetrics().height())

    def set_waited(self, seconds: int) -> None:
        """Show how long the answer has been awaited; the box keeps its size."""
        self.readout.setText(f"{seconds} s" if seconds < 60
                             else f"{seconds // 60}:{seconds % 60:02d}")
        self._place_readout(self.width() - self.PAD_X)

    def paintEvent(self, _event) -> None:
        p = QtGui.QPainter(self)
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
        # Only the background is see-through. Window opacity would fade the text too,
        # and Qt's Wayland backend ignores it.
        background = QtGui.QColor(theme.PANEL)
        background.setAlphaF(min(1.0, max(0.0, self.cfg.opacity)))
        edge = QtGui.QColor(theme.STATES[self.state])
        edge.setAlphaF(0.4)
        box = QtCore.QRectF(self.rect()).adjusted(0.5, 0.5, -0.5, -0.5)
        p.setBrush(background)
        p.setPen(QtGui.QPen(edge, 1))
        p.drawRoundedRect(box, theme.RADIUS_PANEL, theme.RADIUS_PANEL)

        # A satellite on the edge, and the arc it has just come round: a fixed mark in the
        # state's colour, drawn on the line so that it takes no room from the text.
        left, top, turn = box.left(), box.top() + 0.5, 2 * theme.RADIUS_PANEL
        x, low = left + self.ORBIT, min(box.bottom() - turn / 2, top + self.ORBIT)
        path = QtGui.QPainterPath(QtCore.QPointF(left + 0.5, low))
        path.lineTo(left + 0.5, top + turn / 2)
        path.arcTo(QtCore.QRectF(left + 0.5, top, turn, turn), 180, -90)
        path.lineTo(x, top)
        trail = QtGui.QLinearGradient(left, low, x, top)
        edge.setAlphaF(0.0)
        trail.setColorAt(0, edge)
        edge.setAlphaF(1.0)
        trail.setColorAt(0.75, edge)
        p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
        p.setPen(QtGui.QPen(QtGui.QBrush(trail), 2, cap=QtCore.Qt.PenCapStyle.FlatCap))
        p.drawPath(path)
        p.setPen(QtCore.Qt.PenStyle.NoPen)
        p.setBrush(edge)
        p.drawEllipse(QtCore.QPointF(x, top + 2), 2.5, 2.5)
        p.end()


class Overlay(QtWidgets.QWidget):
    """Renders pipeline events. Driven by the UI dispatcher, never by worker threads."""

    dismissed = QtCore.pyqtSignal()  # hidden by the user with a right-click

    def __init__(self, cfg: OverlayConfig, key_held: Callable[[], bool] = lambda: False,
                 mic_level: Callable[[], float | None] | None = None):
        """`key_held` says whether a push-to-talk key is down right now, `mic_level` how
        loud the microphone is (0..1), or None while it is not recording."""
        super().__init__(
            None,
            QtCore.Qt.WindowType.FramelessWindowHint
            | QtCore.Qt.WindowType.WindowStaysOnTopHint
            | QtCore.Qt.WindowType.Tool,
        )
        self.cfg = cfg
        self.setAttribute(QtCore.Qt.WidgetAttribute.WA_TranslucentBackground)
        self.setAttribute(QtCore.Qt.WidgetAttribute.WA_ShowWithoutActivating)
        self.setWindowTitle("gamehail-overlay")

        self.panel = Panel(cfg, self)
        self.card = InfoCard(self, cfg)  # a window of its own, see there
        self.card.dragging.connect(self._card_dragged)
        self._keeper = Keeper(self)  # of where both were dragged to
        self.card.finished.connect(self.hide)
        self.status = self.panel.title
        self.body = self.panel.body

        self._hide_timer = QtCore.QTimer(self)
        self._hide_timer.setSingleShot(True)
        self._hide_timer.timeout.connect(self.hide)

        # Set once the user has dragged the overlay: from then on the configured corner
        # no longer applies, or every streamed chunk would snap it back.
        self._user_moved = False
        self.setCursor(QtCore.Qt.CursorShape.SizeAllCursor)
        self.setToolTip("Drag to move, right-click to hide")
        self._waved_off = False  # the answer now streaming was right-clicked away
        self._dragged = False  # a drag was handed to the compositor and not yet dropped

        # Show Last Answer: the overlay holds the last answer up with no hide timer
        # until the key is pressed again or a new question takes the overlay over.
        self.pinned = False
        # The answer currently streaming in, kept apart from the label so it replaces
        # whatever else is up (a pinned answer, the move box) instead of adding to it.
        self._stream = ""
        self._open = False  # its closing event has not come yet
        self._question = ""  # as heard; empty for a preset, which sends none
        self._tag = ""
        # The question being put now. The previous answer can still be streaming behind
        # it: talking does not stop the backend.
        self._front = ""  # "listening", "transcribing" or "asked" while it has the box
        self._next_question = self._next_tag = ""
        self._transcribing = False  # the next full answer may say why nothing was asked
        # A question asked while another is being answered is dropped without an event,
        # so "Listening" over an unfinished answer has to notice the key going up.
        self._key_held = key_held
        self._key_up = False
        self._key_timer = QtCore.QTimer(self)
        self._key_timer.setInterval(500)
        self._key_timer.timeout.connect(self._check_key)

        self._mic_level = mic_level
        self.panel.metered = mic_level is not None
        self._meter_timer = QtCore.QTimer(self)
        self._meter_timer.setInterval(METER_MS)
        self._meter_timer.timeout.connect(self._read_level)
        self._heard_at = 0.0  # when there last was sound, or a chance of it
        self._mic_open = False
        self._mic_proven = False  # a voice came through in this recording

        # When the question was put. The one being asked and the one being answered each
        # keep their own, like the question text above.
        self._since = self._next_since = 0.0
        self._wait_timer = QtCore.QTimer(self)
        self._wait_timer.setSingleShot(True)
        self._wait_timer.timeout.connect(self._count)
        self._waiting_since = 0.0

    # -- placement ---------------------------------------------------------
    def _place(self) -> None:
        screen = QtGui.QGuiApplication.primaryScreen()
        if not screen:
            return
        area = screen.availableGeometry()
        w = self.cfg.width
        h = self.panel.fit(w, area.height() * 2 // 3)
        self.panel.setGeometry(0, 0, w, h)
        if self.width() != w or self.height() != h:
            self.setFixedSize(w, h)
        if self._user_moved:
            return
        m = self.cfg.margin
        x = area.left() + m if "left" in self.cfg.corner else area.right() - w - m
        y = area.top() + m if "top" in self.cfg.corner else area.bottom() - h - m
        self.move(x, y)

    def _present(self, state: str, title: str = "", body: str = "", **kwargs) -> None:
        self._wait_timer.stop()
        self.panel.set_content(state, title, body, **kwargs)
        self._place()
        # Right-clicked away mid-answer: the rest of it must not bring the box back.
        if not (self._waved_off and state in ("answer", "thinking")):
            self._waved_off = False
            self.show()
        self.card.sync(state)

    def hideEvent(self, event: QtGui.QHideEvent) -> None:
        self._meter_timer.stop()
        self._wait_timer.stop()
        self.card.hide()
        super().hideEvent(event)

    def apply_config(self, corner_changed: bool = False) -> None:
        """Pick up edits the settings window made to the shared OverlayConfig."""
        if corner_changed:
            self._user_moved = False
        self._place()
        self.panel.update()
        self.card.sync(self.panel.state)

    def mousePressEvent(self, event: QtGui.QMouseEvent) -> None:
        if event.button() == QtCore.Qt.MouseButton.RightButton:
            event.accept()
            self._waved_off = self._open
            self.hide()
            self.dismissed.emit()
            return
        if event.button() != QtCore.Qt.MouseButton.LeftButton:
            return super().mousePressEvent(event)
        handle = self.windowHandle()
        if handle is not None and handle.startSystemMove():
            self._user_moved = self._dragged = True
            event.accept()
            return
        log.warning("the compositor refused to move the overlay")
        super().mousePressEvent(event)

    def enterEvent(self, event: QtGui.QEnterEvent) -> None:
        # The compositor owns the pointer during a drag and hands it back on the drop,
        # which arrives as an enter: the box is in place, so the move box can go.
        if self._dragged:
            self._dragged = False
            self._keeper.save()
            self.card.sync(self.panel.state, again=True)
            if self.panel.state == "move":
                self._hide_timer.start(BOTH_MS if self.card.own_place else DROPPED_MS)
        super().enterEvent(event)

    def _card_dragged(self, taken: bool) -> None:
        """The card is being placed: the move box stays, for it to be placed as well."""
        if not taken:
            self._keeper.save()
        if self.panel.state == "move" and self.isVisible():
            self._hide_timer.start(45_000 if taken else BOTH_MS)

    def show_for_moving(self, seconds: int = 45) -> None:
        """Put the overlay on screen with nothing to say, so there is something to grab.

        Asking again while it is up takes it down.
        """
        if self.panel.state == "move" and self.isVisible():
            self.hide()
            return
        self.pinned = self._dragged = False
        self._set_front("")
        self._present("move", "Move overlay",
                      "Drag this box to where answers should appear, and the card to its "
                      "own place. Right-click either to finish." if self.card.own_place else
                      "Drag this box to where answers should appear. "
                      "Right-click to close it.", strong_title=True)
        self._hide_timer.start(seconds * 1000)

    # -- events ------------------------------------------------------------
    def handle(self, kind: str, payload: str) -> None:
        self.card.follow(kind, payload)
        if kind == "card":
            self.card.sync(self.panel.state)
        elif kind == "status":
            self.show_status(payload)
        elif kind == "append":
            if not self._open:
                self._stream = self._question = self._tag = ""
            self._stream += payload
            self._open = True
            self.pinned = False
            if not self._front:
                self._show_stream()  # it may have been hidden since the question
        elif kind == "answer":
            # An empty answer opens a new stream; a full one closes it.
            self.pinned = False
            if not payload:
                self._open_stream()
            elif self._transcribing and not self._closes_stream(payload):
                self.show_notice(payload)
            else:
                self._open = False
                self._stream = payload
                if not self._front:
                    self._finish()
        elif kind == "hide":
            self.pinned = False
            self._set_front("")
            self.hide()
        elif kind == "move_overlay":
            self.show_for_moving()
        elif kind == "show_last":
            self.show_last(payload)
        elif kind == "overlay_config":
            self.apply_config(corner_changed=payload == "corner")
        elif kind == "engine" and payload != "online":
            # The engine went away: what it was streaming will never be closed, and must
            # not come back from behind the next "Listening". A finished answer stays.
            self._open = self._transcribing = False

    def _set_front(self, front: str) -> None:
        self._front = front
        self._key_timer.stop()
        self._meter_timer.stop()

    def show_status(self, text: str) -> None:
        self.pinned = self._waved_off = False
        self._hide_timer.stop()
        if text.startswith("»"):
            self._transcribing = False
            self._set_front("asked")
            self._next_question = text[1:].strip()
            self._next_since = time.monotonic()
            self._show_thinking(self._next_question, self._next_tag, self._next_since)
            return
        name, detail = split_notice(text)
        state = name.lower().rstrip(".… ")
        # Still streaming, or finished behind a "Listening" that is still up.
        unfinished = self._open or self._key_timer.isActive()
        # The screenshot note arrives in the middle of a recording already being metered.
        same_recording = detail.lower() == "screenshot captured" and self._meter_timer.isActive()
        self._set_front(state)
        self._transcribing = state == "transcribing"
        if state == "listening":
            self._next_tag = TAGS.get(detail.lower(), detail)
            if unfinished:
                self._key_up = False
                self._key_timer.start()
        listening = state == "listening"
        if state not in theme.STATES:
            state = "thinking"
        self._present(state, name, tag=self._next_tag, strong_title=True)
        if listening and self._mic_level is not None:
            if not same_recording:
                self._mic_open = self._mic_proven = False
                self._heard_at = time.monotonic()
                self.panel.bars.clear()
            self._meter_timer.start()

    def _read_level(self) -> None:
        """Feed the bars, and say so in words when the microphone carries nothing."""
        level, now = self._mic_level(), time.monotonic()
        if level is None:
            opening = not self._mic_open and now - self._heard_at < OPENING_S
            if not opening and not self._key_held():
                self._meter_timer.stop()  # the recording is over: nothing left to show
                return
            silent = not opening
        else:
            if not self._mic_open:
                self._mic_open = True
                self._heard_at = now  # it took this long to open, not to hear
            if level >= SILENT_LEVEL:
                self._heard_at = now
            self._mic_proven = self._mic_proven or level >= VOICE_LEVEL
            silent = not self._mic_proven and now - self._heard_at >= SILENT_S
        self.panel.bars.push(level or 0.0)
        if silent != (self.panel.state == "silent"):
            self._present("silent" if silent else "listening",
                          "No sound from the mic" if silent else "Listening",
                          tag=self._next_tag, strong_title=True)

    def _check_key(self) -> None:
        """Go back to the unfinished answer if the key went up and nothing came of it."""
        if self._key_held():
            self._key_up = False
        elif not self._key_up:
            self._key_up = True  # one more tick for "transcribing" to arrive
        else:
            self._set_front("")
            if self._open:
                self._show_stream()
            else:
                self._finish()

    def _open_stream(self) -> None:
        # A preset opens one without "»": the last question heard is not this one.
        asked = self._front == "asked"
        self._question = self._next_question if asked else ""
        self._tag = self._next_tag if asked else ""
        self._since = self._next_since if asked else time.monotonic()
        self._stream = ""
        self._open = True
        self._set_front("")
        self._show_stream()

    def _closes_stream(self, text: str) -> bool:
        """Whether a full answer is the end of the open stream, not a notice."""
        return self._open and text in (self._stream.strip(), "no answer")

    def _show_stream(self) -> None:
        if self._stream:
            self._show_text(self._stream)
            self._hide_timer.start(STALL_S * 1000)
        else:
            self._show_thinking(self._question, self._tag, self._since)

    def _finish(self) -> None:
        self.show_answer(self._stream)
        self._stream = self._question = self._tag = ""

    def _show_thinking(self, question: str, tag: str, since: float) -> None:
        if question:
            self._present("thinking", question, "Thinking…", tag=tag)
        else:
            self._present("thinking", "Thinking…", tag=tag, strong_title=True)
        self._hide_timer.start(STALL_S * 1000)
        self._waiting_since = since
        self._count()

    def _count(self) -> None:
        """Show the whole seconds waited, and come back when there is one more."""
        waited = time.monotonic() - self._waiting_since
        if waited >= WAIT_SHOWN_S:
            self.panel.set_waited(int(waited))
        due = max(WAIT_SHOWN_S, int(waited) + 1)
        self._wait_timer.start(max(1, math.ceil((due - waited) * 1000)))

    def _show_text(self, text: str) -> None:
        failure = backend_failure(text)
        self._present("error" if failure else "answer", self._question, failure or text,
                      tag=self._tag)

    def _start_hiding(self) -> None:
        self._hide_timer.stop()
        if self.cfg.hide_after_s > 0:
            self._hide_timer.start(int(self.cfg.hide_after_s * 1000))

    def show_answer(self, text: str) -> None:
        self._show_text(text)
        self._start_hiding()

    def show_notice(self, text: str) -> None:
        """Say why there is no answer: nothing heard, transcription failed."""
        self._transcribing = False
        self._set_front("")
        title, detail = split_notice(text)
        self._present("error", title, detail, strong_title=True)
        self._start_hiding()

    def show_last(self, payload: str, empty_seconds: float = 4.0) -> None:
        """Pin the last answer up (no hide timer), or say briefly that there is none.

        `payload` is JSON {"question", "answer"} from the pipeline, or empty when
        nothing has been answered yet.
        """
        self._set_front("")
        try:
            last = json.loads(payload) if payload else {}
        except ValueError:
            last = {}
        answer = (last.get("answer") or "").strip()
        if not answer:
            self.pinned = False
            self._present("answer", "", "No answer yet - ask something first.")
            self._hide_timer.start(int(empty_seconds * 1000))
            return
        self._hide_timer.stop()
        self.pinned = True
        # Room for the whole question: this view is for reading, not glancing.
        self._present("pinned", last.get("question") or "", backend_failure(answer) or answer,
                      tag="last answer", title_lines=6)
