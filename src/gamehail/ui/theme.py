"""The one look of gamehail: a spacecraft instrument panel at night.

Near-black blue surfaces with thin edges, one cool accent, and a colour per state that
is always paired with a glyph or a word. Every colour and measure the overlay, the
settings, the dialogs and the tray use is named here; docs/ui.md has the table, and
tests/test_ui_theme.py holds the contrast ratios to it.

The theme does not follow the desktop: the overlay sits on a game, and the settings
preview has to look like the overlay. The font does follow it, and so do all sizes.
"""

from __future__ import annotations

import random
from pathlib import Path

from PyQt6 import QtCore, QtGui, QtWidgets

# -- tokens ------------------------------------------------------------------------

# Surfaces, darkest first.
VOID = "#060a14"  # window background, where the stars are
WELL = "#070c17"  # something to type or choose in
PANEL = "#080d18"  # the overlay
CARD = "#0e1626"  # a group of settings
RAISED = "#18243a"  # buttons, popups, tooltips
RAISED_HOVER = "#21314d"
SELECTED = "#1b3f63"

# Lines. LINE only decorates; EDGE outlines a control and keeps 3:1 against its card.
LINE = "#24324a"
EDGE = "#5d7596"

# Text.
TEXT = "#eef3fb"
QUIET = "#b9c6da"  # headings of columns, notes, the question above its answer
OFF = "#7a8aa3"  # disabled

# Signals.
ACCENT = "#7cc8ff"  # answers, selection, focus
AMBER = "#ffc45c"  # working
GREEN = "#7fe3a1"  # listening
RED = "#ff9a90"  # faults

STATES = {
    "listening": GREEN,
    "silent": RED,
    "transcribing": AMBER,
    "thinking": AMBER,
    "answer": ACCENT,
    "pinned": ACCENT,
    "move": ACCENT,
    "error": RED,
}

# The name on an info card, by how rare the thing is. Always written out as well.
TIERS = {
    "common": TEXT,
    "uncommon": GREEN,
    "rare": ACCENT,
    "epic": "#cda6ff",
    "legendary": "#ffb45e",
}

# Spacing steps and corner radii, in px.
XS, S, M, L, XL = 4, 8, 12, 16, 24
RADIUS_CONTROL, RADIUS_PANEL = 4, 8

# Type. Windows use the desktop's font at its own size; notes are a step down from it.
# The overlay's size is the user's `font_size`, its labels two px less but never under 11.
NOTE_SCALE = 0.9
OVERLAY_LABEL_STEP, OVERLAY_LABEL_MIN = 2, 11

# The least opaque background the settings offer. Below it a snow field or a sun behind
# the overlay pulls the labels under 4.5:1.
MIN_OPACITY = 0.8

ICONS = Path(__file__).with_name("icons")


def tabular(font: QtGui.QFont) -> QtGui.QFont:
    """The same font with digits of one width, so a running number does not jitter."""
    if hasattr(font, "setFeature"):  # Qt 6.7
        font.setFeature(QtGui.QFont.Tag("tnum"), 1)
    return font


def note_font(font: QtGui.QFont) -> QtGui.QFont:
    if font.pointSizeF() > 0:
        font.setPointSizeF(font.pointSizeF() * NOTE_SCALE)
    else:
        font.setPixelSize(round(font.pixelSize() * NOTE_SCALE))
    return font


def tint(label: QtWidgets.QWidget, colour: str) -> None:
    """Colour one label through its palette, leaving its disabled colour alone."""
    palette = label.palette()
    for group in (QtGui.QPalette.ColorGroup.Active, QtGui.QPalette.ColorGroup.Inactive):
        palette.setColor(group, QtGui.QPalette.ColorRole.WindowText, QtGui.QColor(colour))
    label.setPalette(palette)
    # Inside a list it would otherwise inherit the list's role, and with it its colour.
    label.setForegroundRole(QtGui.QPalette.ColorRole.WindowText)


# -- applying it -------------------------------------------------------------------


def palette() -> QtGui.QPalette:
    """For everything the stylesheet does not draw itself, all text included."""
    roles, groups = QtGui.QPalette.ColorRole, QtGui.QPalette.ColorGroup
    out = QtGui.QPalette()
    for role, colour in (
        (roles.Window, VOID), (roles.Base, WELL), (roles.AlternateBase, CARD),
        (roles.Button, RAISED), (roles.ToolTipBase, RAISED),
        (roles.WindowText, TEXT), (roles.Text, TEXT), (roles.ButtonText, TEXT),
        (roles.ToolTipText, TEXT), (roles.BrightText, RED), (roles.PlaceholderText, OFF),
        (roles.Highlight, SELECTED), (roles.HighlightedText, TEXT),
        (roles.Link, ACCENT), (roles.LinkVisited, ACCENT),
        (roles.Light, RAISED_HOVER), (roles.Midlight, RAISED), (roles.Mid, LINE),
        (roles.Dark, VOID), (roles.Shadow, VOID),
    ):
        out.setColor(role, QtGui.QColor(colour))
    if hasattr(roles, "Accent"):  # Qt 6.6
        out.setColor(roles.Accent, QtGui.QColor(ACCENT))
    for role in (roles.WindowText, roles.Text, roles.ButtonText, roles.HighlightedText):
        out.setColor(groups.Disabled, role, QtGui.QColor(OFF))
    return out


def stylesheet(font: QtGui.QFont) -> str:
    """Every control in every state. Sizes follow `font`, so a large font just works."""
    metrics = QtGui.QFontMetrics(font)
    line = metrics.height()
    box = max(15, round(line * 0.85))  # tick boxes
    knob = max(14, round(line * 0.8))  # slider handles
    title = line + M
    icon = {p.stem: f"url({p.as_posix()})" for p in ICONS.glob("*.svg")}
    return f"""
QGroupBox {{
    background: {CARD}; border: 1px solid {LINE}; border-radius: {RADIUS_PANEL}px;
    padding: {title}px {S}px {XS}px {S}px; font-weight: 600;
}}
QGroupBox QWidget {{ font-weight: 400; }}
QGroupBox::title {{
    subcontrol-origin: border; subcontrol-position: top left;
    left: {L}px; top: {M}px; color: {TEXT};
}}

QTabWidget::pane {{ border: 0; }}
QTabBar {{ qproperty-drawBase: 0; }}
QTabBar::tab {{
    background: transparent; color: {QUIET}; padding: {S}px {L}px;
    border: 2px solid transparent; border-radius: {RADIUS_CONTROL}px;
    margin-right: {XS}px;
}}
QTabBar::tab:hover {{ color: {TEXT}; background: {CARD}; }}
QTabBar::tab:selected {{ color: {TEXT}; background: {SELECTED}; }}
QTabBar::tab:focus {{ border-color: {ACCENT}; }}

QPushButton {{
    background: {RAISED}; color: {TEXT}; border: 1px solid {EDGE};
    border-radius: {RADIUS_CONTROL}px; padding: 5px {L - 2}px;
}}
QPushButton:hover {{ background: {RAISED_HOVER}; border-color: {QUIET}; }}
QPushButton:pressed {{ background: {SELECTED}; }}
QPushButton:focus {{ border: 2px solid {ACCENT}; padding: 4px {L - 3}px; }}
QPushButton:disabled {{ background: {CARD}; color: {OFF}; border-color: {LINE}; }}
QPushButton:default {{
    background: {ACCENT}; color: {VOID}; border-color: {ACCENT}; font-weight: 600;
}}
QPushButton:default:hover {{ background: {TEXT}; border-color: {TEXT}; }}
QPushButton:default:pressed {{ background: {QUIET}; }}
QPushButton:default:focus {{ border-color: {TEXT}; }}
QPushButton:default:disabled {{ background: {CARD}; color: {OFF}; border-color: {LINE}; }}

QLineEdit, QAbstractSpinBox, QComboBox, VoiceButton, QTextEdit, QPlainTextEdit {{
    background: {WELL}; color: {TEXT}; border: 1px solid {EDGE};
    border-radius: {RADIUS_CONTROL}px; padding: 4px {S}px; min-height: {line}px;
    selection-background-color: {SELECTED}; selection-color: {TEXT};
}}
QLineEdit:hover, QAbstractSpinBox:hover, QComboBox:hover, VoiceButton:hover,
QTextEdit:hover, QPlainTextEdit:hover {{
    background: {WELL}; border-color: {QUIET};
}}
QLineEdit:focus, QAbstractSpinBox:focus, QComboBox:focus, QComboBox:on,
VoiceButton:focus, QTextEdit:focus, QPlainTextEdit:focus {{
    border: 2px solid {ACCENT}; padding: 3px {S - 1}px;
}}
QLineEdit:disabled, QAbstractSpinBox:disabled, QComboBox:disabled,
VoiceButton:disabled, QTextEdit:disabled, QPlainTextEdit:disabled {{
    background: {CARD}; color: {OFF}; border-color: {LINE};
}}
QLineEdit[wrong="true"] {{ border-color: {AMBER}; }}
QFrame#tried {{
    background: {WELL}; border: 1px solid {LINE}; border-radius: {RADIUS_CONTROL}px;
}}
QComboBox QLineEdit, QAbstractSpinBox QLineEdit {{
    background: transparent; border: 0; padding: 0; min-height: 0;
}}
QComboBox::drop-down {{ border: 0; width: {line}px; }}
QComboBox::down-arrow {{ image: {icon["down"]}; width: {box}px; height: {box}px; }}
QComboBox::down-arrow:disabled {{ image: {icon["down-off"]}; }}
QComboBox {{ combobox-popup: 0; }}
QComboBox QAbstractItemView {{
    background: {RAISED}; color: {TEXT}; border: 1px solid {EDGE}; outline: 0;
    padding: {XS}px; selection-background-color: {SELECTED}; selection-color: {TEXT};
}}
QComboBox QAbstractItemView::item {{
    min-height: {line + S}px; padding: 0 {S}px; border-radius: {RADIUS_CONTROL}px;
}}
QComboBox QAbstractItemView::item:selected {{ background: {SELECTED}; color: {TEXT}; }}

QAbstractSpinBox::up-button, QAbstractSpinBox::down-button {{
    subcontrol-origin: border; width: {line + XS}px; border: 0;
    border-left: 1px solid {LINE};
}}
QAbstractSpinBox::up-button {{ subcontrol-position: top right; margin: 2px 2px 0 0; }}
QAbstractSpinBox::down-button {{ subcontrol-position: bottom right; margin: 0 2px 2px 0; }}
QAbstractSpinBox::up-button:hover, QAbstractSpinBox::down-button:hover {{
    background: {RAISED_HOVER};
}}
QAbstractSpinBox::up-button:pressed, QAbstractSpinBox::down-button:pressed {{
    background: {SELECTED};
}}
QAbstractSpinBox::up-arrow {{ image: {icon["up"]}; width: {S + 2}px; height: {S + 2}px; }}
QAbstractSpinBox::down-arrow {{
    image: {icon["down"]}; width: {S + 2}px; height: {S + 2}px;
}}
QAbstractSpinBox::up-arrow:disabled, QAbstractSpinBox::up-arrow:off {{
    image: {icon["up-off"]};
}}
QAbstractSpinBox::down-arrow:disabled, QAbstractSpinBox::down-arrow:off {{
    image: {icon["down-off"]};
}}

QCheckBox {{ spacing: {S}px; padding: 3px 0; }}
QCheckBox::indicator {{
    width: {box}px; height: {box}px; background: {WELL};
    border: 2px solid {EDGE}; border-radius: {RADIUS_CONTROL}px;
}}
QCheckBox::indicator:hover {{ border-color: {QUIET}; }}
QCheckBox::indicator:checked {{
    background: {ACCENT}; border-color: {ACCENT}; image: {icon["check"]};
}}
QCheckBox::indicator:focus {{ border-color: {ACCENT}; background: {SELECTED}; }}
QCheckBox::indicator:checked:focus {{ border-color: {TEXT}; background: {ACCENT}; }}
QCheckBox::indicator:disabled {{ background: {CARD}; border-color: {LINE}; }}
QCheckBox::indicator:checked:disabled {{
    background: {CARD}; border-color: {OFF}; image: {icon["check-off"]};
}}

QSlider {{ min-height: {knob + S}px; }}
QSlider::groove:horizontal {{ height: 4px; border-radius: 2px; background: {EDGE}; }}
QSlider::sub-page:horizontal {{ background: {ACCENT}; border-radius: 2px; }}
QSlider::handle:horizontal {{
    width: {knob - 4}px; border: 2px solid {ACCENT}; background: {CARD};
    border-radius: {knob // 2}px; margin: -{(knob - 4) // 2}px 0;
}}
QSlider::handle:horizontal:hover {{ background: {SELECTED}; }}
QSlider::handle:horizontal:focus {{ background: {ACCENT}; border-color: {TEXT}; }}
QSlider::groove:horizontal:disabled, QSlider::sub-page:horizontal:disabled {{
    background: {LINE};
}}
QSlider::handle:horizontal:disabled {{ border-color: {OFF}; background: {CARD}; }}

QProgressBar {{
    background: {WELL}; color: {TEXT}; border: 1px solid {EDGE}; text-align: center;
    border-radius: {RADIUS_CONTROL}px; min-height: {line}px;
}}
QProgressBar::chunk {{ background: {SELECTED}; border-radius: 3px; }}

QScrollArea {{ background: transparent; border: 0; }}
QScrollBar:vertical {{ background: transparent; width: {M}px; margin: 0; }}
QScrollBar:horizontal {{ background: transparent; height: {M}px; margin: 0; }}
QScrollBar::handle {{ background: {EDGE}; border-radius: 3px; margin: 3px; }}
QScrollBar::handle:vertical {{ min-height: {XL + S}px; }}
QScrollBar::handle:horizontal {{ min-width: {XL + S}px; }}
QScrollBar::handle:hover, QScrollBar::handle:pressed {{ background: {QUIET}; }}
QScrollBar::add-line, QScrollBar::sub-line {{ width: 0; height: 0; }}
QScrollBar::add-page, QScrollBar::sub-page {{ background: transparent; }}

QListView {{
    background: {WELL}; border: 1px solid {EDGE}; outline: 0;
    border-radius: {RADIUS_CONTROL}px; padding: {XS}px;
}}
QListView:focus {{ border-color: {ACCENT}; }}
QListView::item {{ border: 1px solid transparent; border-radius: {RADIUS_CONTROL}px; }}
QListView::item:hover {{ background: {CARD}; }}
QListView::item:selected {{ background: {SELECTED}; }}
QListView::item:selected:focus {{ border-color: {ACCENT}; }}

QToolButton {{
    background: transparent; border: 1px solid transparent; padding: 3px;
    border-radius: {RADIUS_CONTROL}px;
}}
QToolButton:hover {{ background: {RAISED_HOVER}; border-color: {EDGE}; }}
QToolButton:pressed {{ background: {SELECTED}; }}
QToolButton:focus {{ border-color: {ACCENT}; }}

QToolTip {{
    background: {RAISED}; color: {TEXT}; border: 1px solid {EDGE}; padding: {XS}px;
}}

QMenu {{ background: {CARD}; color: {TEXT}; border: 1px solid {EDGE}; padding: {XS}px; }}
QMenu::item {{
    padding: 6px {XL}px 6px {XL + S}px; border: 1px solid transparent;
    border-radius: {RADIUS_CONTROL}px;
}}
QMenu::item:selected {{ background: {SELECTED}; border-color: {ACCENT}; }}
QMenu::item:disabled {{ color: {QUIET}; background: transparent; border-color: transparent; }}
QMenu::separator {{ height: 1px; background: {LINE}; margin: {XS}px {S}px; }}
QMenu::indicator {{
    width: {box - 2}px; height: {box - 2}px; left: {S}px; background: {WELL};
    border: 1px solid {EDGE}; border-radius: 3px;
}}
QMenu::indicator:checked {{
    background: {ACCENT}; border-color: {ACCENT}; image: {icon["check"]};
}}

QDialog, QMessageBox {{ background: {VOID}; }}
"""


def apply(app: QtWidgets.QApplication) -> None:
    """Make every window this process opens use the theme."""
    app.setStyle("Fusion")  # the desktop's own style would draw over parts of the sheet
    app.setPalette(palette())
    app.setStyleSheet(stylesheet(app.font()))


# -- space -------------------------------------------------------------------------


def _stars(count: int = 420, width: int = 2560, height: int = 1600) -> list[tuple]:
    """A fixed sky: the same stars at the same place in every window and at every size."""
    sky = random.Random(18)
    return [(sky.uniform(0, width), sky.uniform(0, height), sky.choice((0.6, 0.6, 0.8, 0.8, 1.3)),
             sky.uniform(0.3, 0.85), sky.choice((TEXT, TEXT, TEXT, ACCENT, AMBER)))
            for _ in range(count)]


def space(size: QtCore.QSize, ratio: float = 1.0) -> QtGui.QPixmap:
    """The backdrop of a window: sparse stars over the lit edge of a planet."""
    image = QtGui.QPixmap(size * ratio)
    image.setDevicePixelRatio(ratio)
    image.fill(QtGui.QColor(VOID))
    p = QtGui.QPainter(image)
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
    p.setPen(QtCore.Qt.PenStyle.NoPen)
    width, height = size.width(), size.height()
    for x, y, radius, alpha, colour in _stars():
        if x < width and y < height:
            star = QtGui.QColor(colour)
            star.setAlphaF(alpha)
            p.setBrush(star)
            p.drawEllipse(QtCore.QPointF(x, y), radius, radius)

    radius = max(width, 700) * 1.35
    planet = QtCore.QRectF(width * 0.8 - radius, height - 150, 2 * radius, 2 * radius)
    rim = QtGui.QLinearGradient(0, 0, width, 0)  # lit from the right
    for stop, alpha in ((0.0, 0.0), (0.35, 0.25), (0.85, 0.8), (1.0, 0.5)):
        colour = QtGui.QColor(EDGE)
        colour.setAlphaF(alpha)
        rim.setColorAt(stop, colour)
    p.setBrush(QtGui.QColor(PANEL))
    p.setPen(QtGui.QPen(QtGui.QBrush(rim), 1.2))
    p.drawEllipse(planet)
    p.end()
    return image


class SpaceWindow:
    """Mixin for a top-level widget: paints `space` behind its children.

    The picture is made when the window changes size and only copied after that.
    """

    _space: QtGui.QPixmap | None = None

    def paintEvent(self, event) -> None:
        ratio = self.devicePixelRatioF()
        if self._space is None or self._space.size() != self.size() * ratio:
            self._space = space(self.size(), ratio)
        p = QtGui.QPainter(self)
        p.drawPixmap(0, 0, self._space)
        p.end()
