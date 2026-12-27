"""The info card in the game: what the answer was about, under the answer box.

The engine builds the card (`docs/cards.md`); this draws it. The page for OBS
(`rust/crates/gamehaild/assets/obs.html`) draws the same one, and the two are one design:
the measures below are the page's, in multiples of the text size. Change both.

The card is a window of its own, a popup of the answer box, and not a part of it:

- A Wayland client cannot place a window or learn where one is, so it cannot tell whether
  there is room under the box. A popup is placed by the compositor, relative to its parent:
  under it, above it when only there is room, and shorter when there is not enough of either.
- It goes where the box goes, without having to know.
- The box keeps its size, so where the user dragged it, which KWin's rule remembers, means
  the same with a card and without. (KWin also grows a window about its middle: one window
  with both would jump each time a card came or went.)
- Beside the narrower card the game stays clickable.

A popup of this kind never takes the keyboard, and lies over a fullscreen game. On X11 the
window is placed here, by the same rules.

With `card_place = "own"` it is a window like the answer box instead, dragged by itself
and remembered by a KWin rule of its own (scripts/install-kwin-rule.sh). That window keeps
one size whatever the card: KWin would move it a little with each change. The card is
drawn at its top, and the empty rest is masked, so clicks there reach the game.

Nothing here has a timer. The text is laid out when the card changes and only drawn after
that, and it is drawn only when it changed.
"""

from __future__ import annotations

import json
import logging
import math
from dataclasses import dataclass, field

from PyQt6 import QtCore, QtGui, QtWidgets

from ..config import OverlayConfig
from . import theme

log = logging.getLogger(__name__)

# -- measures, in multiples of the text size, as in obs.html ----------------------------

WIDTH, WIDE = 23, 28  # wide: three things side by side
PAD_X, PAD_TOP, PAD_BOTTOM = 1.0, 0.8, 0.75
GAP = 0.8  # between a label and its value, and between the box and the card
CELL_GAP = 0.7  # between the columns of a comparison
RULE = 0.6  # above and below a line
NAME, FIGURE, SMALL, FOOT = 1.3, 1.5, 0.86, 0.8
LABEL_SHARE = 0.45  # a label may take this much of the width
UNDER_FIGURE = 0.15
STRIP = 2  # px, the line in the tier's colour

NORMAL, BOLD = QtGui.QFont.Weight.Normal, QtGui.QFont.Weight.Bold
DEMI = QtGui.QFont.Weight.DemiBold
LEFT, RIGHT = QtCore.Qt.AlignmentFlag.AlignLeft, QtCore.Qt.AlignmentFlag.AlignRight

TONES = {"better": theme.GREEN, "price": theme.AMBER, "old": theme.RED}

# xdg_positioner: slide sideways, else to the other side of the box, else be shorter.
SLIDE_X, FLIP_Y, RESIZE_Y = 1, 8, 32


def _text(value) -> str:
    return value if isinstance(value, str) else ""


def _dicts(value) -> list[dict]:
    return [v for v in value if isinstance(v, dict)] if isinstance(value, list) else []


def read(payload: str) -> dict | None:
    """The card in an event's payload; None for no card, or for something that is not one."""
    try:
        card = json.loads(payload) if payload else None
    except ValueError:
        log.warning("ignored a card that is not JSON: %.80r", payload)
        return None
    return checked(card)


def checked(card) -> dict | None:
    return card if isinstance(card, dict) and _text(card.get("name")) else None


# -- laying it out -----------------------------------------------------------------------


@dataclass
class Picture:
    """A card laid out for one width: what to draw, and where."""

    width: int
    height: int = 0
    pad: int = 0
    tier: str = theme.ACCENT
    texts: list[tuple[QtGui.QTextLayout, QtCore.QPointF]] = field(default_factory=list)
    rules: list[int] = field(default_factory=list)  # y of each line across
    left_out: int = 0  # rows there was no room for

    def words(self) -> list[str]:
        return [layout.text() for layout, _at in self.texts]


class _Pen:
    """Sets text into a picture, top to bottom."""

    def __init__(self, size: int, width: int):
        self.size = size
        self.left = round(PAD_X * size)
        self.picture = Picture(width, pad=self.left)
        self.inner = width - 2 * self.left
        self.y = float(round(PAD_TOP * size))

    def font(self, scale: float = 1.0, weight=NORMAL) -> QtGui.QFont:
        font = theme.tabular(QtGui.QFont(QtWidgets.QApplication.font()))
        font.setPixelSize(max(min(self.size, theme.OVERLAY_LABEL_MIN), round(scale * self.size)))
        font.setWeight(weight)
        return font

    @staticmethod
    def advance(font: QtGui.QFont, text: str) -> int:
        return math.ceil(QtGui.QFontMetricsF(font).horizontalAdvance(text)) + 1

    def put(self, parts, x: float, y: float, width: float, *, align=LEFT, lines: int = 3,
            spacing: float = 1.38) -> float:
        """Set `parts`, each (text, font, colour), as one paragraph. Returns its height.

        `lines` is a guard against a name or a list of places without end: past it the text
        ends in an ellipsis.
        """
        parts = [part for part in parts if part[0]]
        if not parts:
            return 0.0
        text, base = "".join(part[0] for part in parts), parts[0][1]
        line = spacing * max(part[1].pixelSize() for part in parts)
        layout = self._broken(text, parts, base, width, align)
        if layout.lineCount() > lines:
            last = layout.lineAt(lines - 1)
            rest = QtGui.QFontMetricsF(base).elidedText(
                text[last.textStart():], QtCore.Qt.TextElideMode.ElideRight, width - 2)
            layout = self._broken(text[:last.textStart()] + rest, parts, base, width, align)
        elif layout.lineCount() > 1:
            # Lines of about one length, not a last one of a single word: the narrowest
            # width that takes no more lines.
            # Never narrower than its longest word, which would be broken in two.
            word = max((self.advance(base, word) for word in text.split()), default=0)
            low, high, count = max(width / 2, min(word, width)), width, layout.lineCount()
            while high - low > 2:
                middle = (low + high) / 2
                if self._broken(text, parts, base, middle, align).lineCount() > count:
                    low = middle
                else:
                    high = middle
            layout = self._broken(text, parts, base, high, align)
            x += width - high if align == RIGHT else 0
        for index in range(layout.lineCount()):
            row = layout.lineAt(index)
            row.setPosition(QtCore.QPointF(0, index * line + (line - row.height()) / 2))
        self.picture.texts.append((layout, QtCore.QPointF(x, y)))
        return layout.lineCount() * line

    @staticmethod
    def _broken(text, parts, base, width, align) -> QtGui.QTextLayout:
        layout = QtGui.QTextLayout(text, base)
        option = QtGui.QTextOption(align)
        option.setWrapMode(QtGui.QTextOption.WrapMode.WrapAtWordBoundaryOrAnywhere)
        layout.setTextOption(option)
        layout.setCacheEnabled(True)
        formats, start = [], 0
        for piece, font, colour in parts:
            run = QtGui.QTextLayout.FormatRange()
            run.start, run.length = start, len(piece)
            run.format.setFont(font)
            run.format.setForeground(QtGui.QColor(colour))
            formats.append(run)
            start += len(piece)
        layout.setFormats(formats)
        layout.beginLayout()
        while (line := layout.createLine()).isValid():
            line.setLineWidth(max(1.0, width))
        layout.endLayout()
        return layout

    def line(self, parts, **how) -> None:
        """One paragraph over the whole width."""
        self.y += self.put(parts, self.left, self.y, self.inner, **how)

    def rule(self) -> None:
        self.y += RULE * self.size
        self.picture.rules.append(round(self.y))
        self.y += 1 + RULE * self.size


def compose(card: dict, size: int, width: int, room: int | None = None) -> Picture | None:
    """Lay `card` out for a text size and a width, in at most `room` px of height.

    What there is no room for goes in this order: rows, each time the last one of the
    longest group, so that something of each group stays; the notes; the source. The name
    and the headline numbers stay. None if there is no room even for those.
    """
    rows, foot = _dicts(card.get("rows")), 2
    kept = list(range(len(rows)))
    while True:
        picture = _compose(card, size, width, [rows[i] for i in kept], len(rows) - len(kept),
                           foot)
        if room is None or picture.height <= room:
            return picture
        if kept:
            groups: dict[str, list[int]] = {}
            for index in kept:
                groups.setdefault(_text(rows[index].get("group")), []).append(index)
            kept.remove(max(groups.values(), key=len)[-1])
        elif foot:
            foot -= 1
        else:
            return None


def _compose(card: dict, size: int, width: int, rows: list[dict], left_out: int,
             foot: int) -> Picture:
    pen = _Pen(size, width)
    small = pen.font(SMALL)
    tier = _text(card.get("tier"))
    known = theme.TIERS.get(tier)
    pen.picture.tier = known or theme.ACCENT
    pen.picture.left_out = left_out

    # What it is.
    pen.line([(_text(card.get("name")), pen.font(NAME, BOLD), known or theme.TEXT)],
             spacing=1.22)
    subtitle, aside = _text(card.get("subtitle")), _text(card.get("aside"))
    rarity = tier.capitalize() if known else ""
    right = aside or rarity
    if subtitle or right:
        beside = min(pen.advance(small, right), pen.inner // 2) if right else 0
        taken = beside + GAP * size if right else 0
        pen.y += max(
            pen.put([(subtitle, small, theme.QUIET)], pen.left, pen.y, pen.inner - taken),
            pen.put([(right, small, theme.QUIET)], pen.left + pen.inner - beside, pen.y,
                    beside, align=RIGHT))
    if aside and rarity:
        pen.line([(rarity, small, theme.QUIET)])
    if _text(card.get("nearest_to")):
        pen.line([(f"Nearest match for “{_text(card['nearest_to'])}”", small, theme.AMBER)])

    figures = _dicts(card.get("figures"))
    if figures:
        pen.rule()
        _figures(pen, figures)
    columns = [_text(name) for name in card.get("columns") or []]
    # Rows before the first with values are no part of the table: a site's facts over its loot.
    lead = len(rows) if not columns else next(
        (at for at, row in enumerate(rows) if not _plain(row)), len(rows))
    if lead:
        _rows(pen, rows[:lead], bool(figures))
    if rows[lead:]:
        pen.rule()
        _table(pen, columns, rows[lead:])

    # Where it is from.
    end = [_text(note) for note in card.get("notes") or []] if foot > 1 else []
    if left_out:
        end.append(f"{left_out} more line{'s' * (left_out > 1)}, no room here")
    if foot:
        end.append(_text(card.get("footer")))
    if any(end):
        pen.rule()
        for text in end:
            pen.line([(text, pen.font(FOOT), theme.QUIET)])
    pen.picture.height = math.ceil(pen.y + PAD_BOTTOM * size)
    return pen.picture


def _figures(pen: _Pen, figures: list[dict]) -> None:
    """Number, then label, two to a line; one with small print has a line to itself, with
    the label on the left."""
    big, unit, small = pen.font(FIGURE, BOLD), pen.font(SMALL, DEMI), pen.font(SMALL)
    x = pen.left  # where the next one of a pair begins
    height = 0.0
    for figure in figures:
        value, label = _text(figure.get("value")), _text(figure.get("label"))
        colour = TONES.get(_text(figure.get("tone")), theme.TEXT)
        if _text(figure.get("detail")):
            pen.y, x, height = pen.y + height, pen.left, 0.0
            wide = min(pen.advance(big, value), pen.inner)
            beside = pen.inner - wide - GAP * pen.size
            over = beside < 3 * pen.size  # a number as wide as the card
            if over:
                pen.line([(label, pen.font(), theme.QUIET)])
            line = pen.put([(value, big, colour)], pen.left + pen.inner - wide, pen.y, wide,
                           align=RIGHT, spacing=1.2)
            if not over:
                line = max(line, pen.put([(label, pen.font(), theme.QUIET)], pen.left, pen.y,
                                         beside))
            pen.y += line
            pen.line([(_text(figure["detail"]), small, theme.QUIET)], align=RIGHT, spacing=1.3)
            continue
        wide = pen.advance(big, value) + pen.advance(unit, "  " + label)
        parts = [(value, big, colour), ("  " + label if label else "", unit, theme.QUIET)]
        if x > pen.left and x + GAP * pen.size + wide <= pen.left + pen.inner:
            height = max(height, pen.put(parts, pen.left + pen.inner - wide, pen.y, wide,
                                         align=RIGHT, spacing=1.2))
            pen.y, x, height = pen.y + height, pen.left, 0.0
        else:
            pen.y += height
            height = pen.put(parts, pen.left, pen.y, pen.inner, spacing=1.2)
            x = pen.left + wide
    pen.y += height + UNDER_FIGURE * pen.size


def _rows(pen: _Pen, rows: list[dict], figures: bool) -> None:
    plain, small = pen.font(), pen.font(SMALL)
    group = None
    for row in rows:
        now = _text(row.get("group"))
        # The first numbers belong to the headline ones above them.
        if now != group and not (group is None and figures and now == "stats"):
            pen.rule()
        group = now
        label = _text(row.get("label"))
        # A long label has the room a short value leaves it.
        said = _text(row.get("value")) + (" → " + _text(row["to"]) if _text(row.get("to")) else "")
        needs = max(pen.advance(plain, said), pen.advance(small, _text(row.get("detail"))))
        spare = pen.inner - GAP * pen.size - needs
        beside = (min(pen.advance(plain, label), int(max(LABEL_SHARE * pen.inner, spare)))
                  if label else 0)
        x = pen.left + beside + (GAP * pen.size if label else 0)
        width = pen.left + pen.inner - x
        left = pen.put([(label, plain, theme.QUIET)], pen.left, pen.y, beside)
        value = [(_text(row.get("value")), plain, TONES.get(_text(row.get("tone")), theme.TEXT))]
        if _text(row.get("to")):
            value.append((" → " + _text(row["to"]), plain, theme.GREEN))
        right = pen.put(value, x, pen.y, width, align=RIGHT)
        right += pen.put([(_text(row.get("detail")), small, theme.QUIET)], x, pen.y + right,
                         width, align=RIGHT, lines=2, spacing=1.3)
        pen.y += max(left, right) + 0.12 * pen.size


def _index(value) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _at(values, index: int) -> str:
    return _text(values[index]) if isinstance(values, list) and index < len(values) else ""


def _plain(row: dict) -> bool:
    """A row with a value and no values: in a card with columns, one over the table."""
    return not _list(row.get("values")) and bool(_text(row.get("value")))


def _heading(row: dict) -> bool:
    """A row of a table with a label alone: a heading over the rows after it."""
    return not _list(row.get("values")) and not _text(row.get("value"))


def _list(value) -> list:
    return value if isinstance(value, list) else []


def _wide(card: dict) -> bool:
    """Three things side by side, or two with what crafting makes of them, or a table with
    headings: a list of things by name, with long names."""
    rows = _dicts(card.get("rows"))
    lists = [row.get("to_values") for row in rows]
    crafted = any(_text(value) for values in lists if isinstance(values, list)
                  for value in values)
    columns = card.get("columns")
    columns = columns if isinstance(columns, list) else []
    return len(columns) > 2 or crafted or bool(columns and any(map(_heading, rows)))


def _table(pen: _Pen, columns: list[str], rows: list[dict]) -> None:
    plain, bold, head = pen.font(), pen.font(1.0, BOLD), pen.font(0.9, DEMI)

    def cell(row: dict, index: int) -> list[tuple]:
        """A value, and what crafting makes of it. The best of a line stands out, and the
        others stand back."""
        best, colour = _index(row.get("best")), TONES.get(_text(row.get("tone")), theme.TEXT)
        if best is not None and best != index:
            colour = theme.QUIET
        parts = [(_at(row.get("values"), index) or "–", bold if best == index else plain, colour)]
        if to := _at(row.get("to_values"), index):
            crafted = bold if _index(row.get("best_to")) == index else plain
            parts.append((" → " + to, crafted, theme.GREEN))
        return parts

    # A heading first stands in the line of the column names, where a label would be.
    top = rows[0] if _heading(rows[0]) else None
    group = _text(top.get("group")) if top else None
    rows = rows[1:] if top else rows
    title = _text(top.get("label")) if top else ""
    lines = [row for row in rows if not _heading(row)]
    cells = [[cell(row, index) for index in range(len(columns))] for row in lines]
    gap = CELL_GAP * pen.size
    wants = [max([pen.advance(head, name)]
                 + [sum(pen.advance(font, text) for text, font, _ in line[i]) for line in cells])
             for i, name in enumerate(columns)]
    # A long label has the room short values leave it, as in an HTML table.
    spare = pen.inner - gap * len(columns) - sum(wants)
    labels = min(max([pen.advance(plain, _text(row.get("label"))) for row in lines]
                     + [pen.advance(head, title)]),
                 int(max(LABEL_SHARE * pen.inner, spare)))
    room = pen.inner - labels - gap * len(columns)
    widths = _share(room, wants)
    # Room to spare goes to each column in proportion, as in an HTML table.
    stretch = max(1.0, pen.inner / (labels + sum(widths) + gap * len(widths)))
    widths = [stretch * (width + gap) - gap for width in widths]

    def line(texts: list[list[tuple]], heading: bool, label: list[tuple]) -> None:
        x = pen.left + pen.inner - sum(widths) - gap * (len(widths) - 1)
        first, heights = len(pen.picture.texts), []
        for parts, width in zip(texts, widths):
            heights.append(pen.put(parts, x, pen.y, width, align=RIGHT))
            x += width + gap
        heights.append(pen.put(label, pen.left, pen.y, labels))
        tall = max(heights)
        if heading:  # one of a single line stands level with the end of a longer one
            for (_layout, at), height in zip(pen.picture.texts[first:], heights):
                at.setY(at.y() + tall - height)
        pen.y += tall + 0.16 * pen.size

    line([[(name or " ", head, theme.TEXT)] for name in columns], True,
         [(title, head, theme.TEXT)])
    lines = iter(cells)
    for row in rows:
        now = _text(row.get("group"))
        if group is not None and now != group:
            pen.rule()
        group = now
        if _heading(row):
            pen.line([(_text(row.get("label")), head, theme.TEXT)])
            pen.y += 0.16 * pen.size
        else:
            line(next(lines), False, [(_text(row.get("label")), plain, theme.QUIET)])


def _share(room: float, wants: list[int]) -> list[float]:
    """Widths for columns: what each wants, and if that is too much, the widest give way."""
    widths, left = [float(want) for want in wants], room
    for count, index in enumerate(sorted(range(len(wants)), key=wants.__getitem__)):
        widths[index] = min(widths[index], left / (len(wants) - count))
        left -= widths[index]
    return widths


# -- drawing it --------------------------------------------------------------------------


def draw(p: QtGui.QPainter, picture: Picture, opacity: float) -> None:
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
    box = QtCore.QRectF(0, 0, picture.width, picture.height)
    background = QtGui.QColor(theme.PANEL)
    background.setAlphaF(min(1.0, max(0.0, opacity)))
    p.setBrush(background)
    p.setPen(QtCore.Qt.PenStyle.NoPen)
    p.drawRoundedRect(box, theme.RADIUS_PANEL, theme.RADIUS_PANEL)
    # The tier's colour lies inside the dark edge, or white would be lost on a bright scene.
    inside = QtGui.QPainterPath()
    inside.addRoundedRect(box.adjusted(1, 1, -1, -1), theme.RADIUS_PANEL - 1,
                          theme.RADIUS_PANEL - 1)
    strip = QtGui.QPainterPath()
    strip.addRect(QtCore.QRectF(1, 1, picture.width - 2, STRIP))
    p.fillPath(inside & strip, QtGui.QColor(picture.tier))
    p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
    p.setPen(QtGui.QPen(QtGui.QColor(theme.LINE), 1))
    p.drawRoundedRect(box.adjusted(0.5, 0.5, -0.5, -0.5), theme.RADIUS_PANEL,
                      theme.RADIUS_PANEL)
    for y in picture.rules:
        p.fillRect(picture.pad, y, picture.width - 2 * picture.pad, 1,
                   QtGui.QColor(theme.LINE))
    for layout, at in picture.texts:
        layout.draw(p, at)


SAMPLE = {
    "version": 1, "id": "sample", "kind": "weapon", "name": "Info card", "tier": "legendary",
    "subtitle": "Drag this card where you want it", "aside": "", "nearest_to": "",
    "figures": [], "columns": [], "notes": [], "build": "", "prices": None, "partial": False,
    "footer": "Right-click to finish",
    "rows": [{"group": "stats", "label": label, "value": value, "to": "", "estimated": False,
              "detail": "", "tone": "plain", "values": []}
             for label, value in (("Most cards", "are about this tall"), ("Damage", "154"),
                                  ("Fire rate", "560 rpm"), ("Range", "1,100 m"),
                                  ("Loot", "Weapon boxes"), ("Buy for", "5,409 aUEC"))],
}
OWN_TITLE = "gamehail-info-card"  # what the KWin rule goes by
OWN_HEIGHT = 40  # of the window in its own place, in multiples of the text size


class InfoCard(QtWidgets.QWidget):
    """The card's window, and which card is up. Driven by the overlay on the Qt thread:
    :meth:`follow` with each event, :meth:`sync` when the answer box changed."""

    dragging = QtCore.pyqtSignal(bool)  # in its own place: taken, or dropped
    finished = QtCore.pyqtSignal()  # right-clicked away while being placed

    def __init__(self, box: QtWidgets.QWidget, cfg: OverlayConfig):
        super().__init__(box, self._flags(own=False))
        self.box, self.cfg = box, cfg
        self._own = False  # which kind of window it is now
        self._dragged = self._placed = False
        self.setAttribute(QtCore.Qt.WidgetAttribute.WA_TranslucentBackground)
        self.setAttribute(QtCore.Qt.WidgetAttribute.WA_ShowWithoutActivating)
        self.setFocusPolicy(QtCore.Qt.FocusPolicy.NoFocus)
        self._dress()
        self.current: dict | None = None  # of the answer streaming in, or the last one
        self.pinned: dict | None = None  # of Show Last Answer
        self.picture: Picture | None = None
        self._laid: tuple | None = None  # what `picture` was made from
        self._asked: QtCore.QRect | None = None  # of the compositor
        self._whole: tuple[dict, int, int, int] | None = None  # and what for: see `_fit`
        self._waved_off = False
        self._state = ""  # of the answer box
        box.installEventFilter(self)

    # -- under the box, or in its own place ----------------------------------
    @staticmethod
    def _flags(own: bool) -> QtCore.Qt.WindowType:
        kind = QtCore.Qt.WindowType
        return ((kind.Tool if own else kind.ToolTip) | kind.FramelessWindowHint
                | kind.WindowStaysOnTopHint | kind.WindowDoesNotAcceptFocus)

    def _dress(self) -> None:
        self.setWindowTitle(OWN_TITLE if self._own else "gamehail-card")
        shape = QtCore.Qt.CursorShape
        self.setCursor(shape.SizeAllCursor if self._own else shape.ArrowCursor)
        self.setToolTip("Drag to move, right-click to hide" if self._own
                        else "Right-click to hide this card")

    @property
    def own_place(self) -> bool:
        return self.cfg.card and self.cfg.card_place == "own"

    def _become(self, own: bool) -> None:
        """The one kind of window or the other; a popup cannot turn into a window."""
        if own == self._own:
            return
        self.hide()
        self._own, self._laid, self._asked, self._whole = own, None, None, None
        self._placed = False
        self.clearMask()
        self.setMinimumSize(0, 0)
        self.setMaximumSize(16777215, 16777215)
        self.setParent(None if own else self.box, self._flags(own))
        self._dress()

    def _stand_alone(self, card: dict, size: int) -> None:
        screen = self.screen() or QtGui.QGuiApplication.primaryScreen()
        tall = min(OWN_HEIGHT * size, screen.availableGeometry().height())
        wide = _wide(card)
        if not self._lay_out(card, size, (WIDE if wide else WIDTH) * size, tall):
            self.hide()
            return
        self.setFixedSize(WIDE * size, tall)
        self.setMask(QtGui.QRegion(0, 0, self.picture.width, self.picture.height))
        if not self._placed and not QtGui.QGuiApplication.platformName().startswith("wayland"):
            corner = self.box.geometry().topRight()
            self.move(corner.x() + round(GAP * size), corner.y())
        self._placed = True
        self.show()

    def enterEvent(self, event: QtGui.QEnterEvent) -> None:
        # As for the answer box: the pointer comes back from the compositor on the drop.
        if self._dragged:
            self._dragged = False
            self.dragging.emit(False)
        super().enterEvent(event)

    # -- which card --------------------------------------------------------
    def follow(self, kind: str, payload: str) -> None:
        if kind == "card":
            card = read(payload)
            if card and self.pinned and card.get("id") == self.pinned.get("id"):
                self.pinned = card  # filled in further while it is up
            self.current = card
        elif kind == "answer" and not payload:
            self.current, self._waved_off = None, False  # another answer begins
        elif kind == "show_last":
            try:
                self.pinned = checked(json.loads(payload).get("card")) if payload else None
            except (ValueError, AttributeError):
                self.pinned = None
            self._waved_off = False

    def _wanted(self, state: str) -> dict | None:
        if not self.cfg.card or self._waved_off or not self.box.isVisible():
            return None
        return {"answer": self.current, "pinned": self.pinned,
                "move": SAMPLE if self.own_place else None}.get(state)

    def mousePressEvent(self, event: QtGui.QMouseEvent) -> None:
        event.accept()  # not the box's, which would go as well
        if event.button() == QtCore.Qt.MouseButton.RightButton:
            if self._state == "move":
                self.finished.emit()
                return
            self._waved_off = True
            self.hide()
        elif event.button() == QtCore.Qt.MouseButton.LeftButton and self._own:
            handle = self.windowHandle()
            if handle is not None and handle.startSystemMove():
                self._dragged = True
                self.dragging.emit(True)

    # -- its window --------------------------------------------------------
    def sync(self, state: str, again: bool = False) -> None:
        """Show, change, move or hide it, to fit the box as it is now. `again` places it
        anew though nothing changed here: the box was moved."""
        self._state = state
        if state == "move":
            self._waved_off = False
        self._become(self.own_place)
        card = self._wanted(state)
        if card is None:
            self.hide()
            return
        size = self.cfg.font_size
        if self._own:
            self._stand_alone(card, size)
            return
        wide = _wide(card)
        width = min((WIDE if wide else WIDTH) * size, self.box.width())
        if QtGui.QGuiApplication.platformName().startswith("wayland"):
            self._ask_for_place(card, size, width, again)
        else:
            self._take_place(card, size, width)

    def eventFilter(self, watched, event: QtCore.QEvent) -> bool:
        # Never on Wayland, where the card goes along by itself.
        if event.type() == QtCore.QEvent.Type.Move and self.isVisible() and not self._own:
            self.sync(self._state)
        return super().eventFilter(watched, event)

    def _lay_out(self, card: dict, size: int, width: int, room: int | None) -> bool:
        """Whether there is room for something of it."""
        made_from = (json.dumps(card, sort_keys=True), size, width, room, self.cfg.opacity)
        if made_from != self._laid:
            self._laid = made_from
            self.picture = compose(card, size, width, room)
            self.setAccessibleName("\n".join(self.picture.words()) if self.picture else "")
            self.update()
        return self.picture is not None

    def _take_place(self, card: dict, size: int, width: int) -> None:
        """Where a window may place itself: under the box, or above it if only there is room,
        or if there is too little of either, where there is more."""
        box, gap = self.box.geometry(), round(GAP * size)
        screen = QtGui.QGuiApplication.screenAt(box.center()) or self.box.screen()
        area = screen.availableGeometry()
        below = area.bottom() + 1 - (box.bottom() + 1 + gap)
        above = box.top() - gap - area.top()
        whole = compose(card, size, width)
        under = whole.height <= below or (whole.height > above and below >= above)
        room = below if under else above
        if not self._lay_out(card, size, width, None if whole.height <= room else room):
            self.hide()
            return
        height = self.picture.height
        x = max(area.left(), min(box.left(), area.right() + 1 - width))
        self.setGeometry(x, box.bottom() + 1 + gap if under else box.top() - gap - height,
                         width, height)
        self.show()

    def _ask_for_place(self, card: dict, size: int, width: int, again: bool) -> None:
        """The same, done by the compositor. Where it has too little room it makes the
        window shorter, and `_fit` cuts the card to that."""
        box, gap = self.box.size(), round(GAP * size)
        height = compose(card, size, width).height
        self._whole = (card, size, width, height)
        wanted = QtCore.QRect(0, box.height() + gap, width, height)
        if again:
            self.hide()  # a popup that is up is not placed anew for that
        if not self.isVisible() or wanted != self._asked:
            self._asked = wanted
            self.winId()
            window, edge = self.windowHandle(), QtCore.Qt.Edge
            # Properties of Qt's Wayland plugin, there being no public API. Without them the
            # card still goes where `wanted` says: under the box.
            for name, value in (
                ("AnchorRect", QtCore.QRect(0, -gap, box.width(), box.height() + 2 * gap)),
                ("Anchor", edge.BottomEdge | edge.LeftEdge),
                ("Gravity", edge.BottomEdge | edge.RightEdge),
                ("ConstraintAdjustment", SLIDE_X | FLIP_Y | RESIZE_Y),
            ):
                window.setProperty(f"_q_waylandPopup{name}", value)
            self.setGeometry(wanted)
        self._fit()
        self.show()

    def _fit(self) -> None:
        card, size, width, height = self._whole
        self._lay_out(card, size, width, None if self.height() >= height else self.height())

    def resizeEvent(self, event: QtGui.QResizeEvent) -> None:
        super().resizeEvent(event)
        if self._whole is not None:
            self._fit()

    def paintEvent(self, _event) -> None:
        if self.picture is None:
            return
        p = QtGui.QPainter(self)
        draw(p, self.picture, self.cfg.opacity)
        p.end()
