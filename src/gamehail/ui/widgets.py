"""Small building blocks that the pages of the settings window share."""

from __future__ import annotations

from collections.abc import Callable

from PyQt6 import QtCore, QtWidgets

from . import theme


def sentence(text: str) -> str:
    return text[:1].upper() + text[1:]


def hint(text: str = "") -> QtWidgets.QLabel:
    """Explanatory text: quieter, and one step smaller."""
    label = QtWidgets.QLabel(text)
    label.setFont(theme.note_font(label.font()))
    theme.tint(label, theme.QUIET)
    label.setWordWrap(True)
    if not text:  # showing it before it has a parent would open a window
        label.hide()
    return label


def say(label: QtWidgets.QLabel, text: str) -> None:
    """Set a label that takes no room while it has nothing to say."""
    label.setText(text)
    label.setVisible(bool(text))


def row_of(*widgets, stretch: int | None = 0) -> QtWidgets.QHBoxLayout:
    row = QtWidgets.QHBoxLayout()
    row.setContentsMargins(0, 0, 0, 0)
    row.setSpacing(theme.S)
    for index, widget in enumerate(widgets):
        row.addWidget(widget, 1 if index == stretch else 0)
    if stretch is None:
        row.addStretch(1)
    return row


def later(owner: QtCore.QObject, ms: int, job: Callable[[], object]) -> None:
    """Do `job` in a moment, unless `owner` has been deleted by then."""
    timer = QtCore.QTimer(owner, singleShot=True)
    timer.timeout.connect(job)
    timer.timeout.connect(timer.deleteLater)
    timer.start(ms)
