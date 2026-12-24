"""System tray icon: status at a glance, quick toggles, and a way into settings."""

from __future__ import annotations

import logging
from queue import Queue

from PyQt6 import QtCore, QtGui, QtWidgets

from ..config import Config
from ..overlay import draw_glyph
from . import theme
from .settings import ACTIONS, SettingsWindow

log = logging.getLogger(__name__)


def make_icon(state: str) -> QtGui.QIcon:
    """The state's glyph on a small dark dial, readable on a light panel and a dark one."""
    size = 64
    colour = theme.STATES.get(state, theme.ACCENT)
    pix = QtGui.QPixmap(size, size)
    pix.fill(QtCore.Qt.GlobalColor.transparent)
    p = QtGui.QPainter(pix)
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
    p.setBrush(QtGui.QColor(theme.PANEL))
    p.setPen(QtGui.QPen(QtGui.QColor(colour), 4))
    p.drawEllipse(QtCore.QRectF(5, 5, size - 10, size - 10))
    if state == "ready":  # nothing going on: the dial is an orbit, with a moon on it
        p.setBrush(QtGui.QColor(colour))
        p.setPen(QtCore.Qt.PenStyle.NoPen)
        p.drawEllipse(QtCore.QPointF(32, 32), 11, 11)
        p.setPen(QtGui.QPen(QtGui.QColor(theme.PANEL), 3))
        p.drawEllipse(QtCore.QPointF(51, 13), 9, 9)
    else:
        draw_glyph(p, state, QtCore.QRectF(16, 16, size - 32, size - 32), colour)
    p.end()
    return QtGui.QIcon(pix)


class Tray(QtCore.QObject):
    """Owns the tray icon and the settings window.

    State arrives on the same event queue the overlay drains, so worker threads never
    touch widgets.
    """

    def __init__(self, cfg: Config, events: Queue, pipeline=None, parent=None):
        super().__init__(parent)
        self.cfg = cfg
        self.events = events
        self.pipeline = pipeline
        self._settings: SettingsWindow | None = None

        self.icon = QtWidgets.QSystemTrayIcon(make_icon("ready"))
        self.icon.setToolTip("gamehail: Ready")
        self.icon.activated.connect(self._on_activated)
        self.icon.setContextMenu(self._menu())
        self.icon.show()

    # -- menu --------------------------------------------------------------
    def _menu(self) -> QtWidgets.QMenu:
        menu = QtWidgets.QMenu()

        self.status_action = menu.addAction("Ready")
        self.status_action.setEnabled(False)
        # Display only: where answers go is edited in settings.
        self.route_actions = {}
        for name in ("ask_voice", "ask_broadcast"):
            self.route_actions[name] = menu.addAction("")
            self.route_actions[name].setEnabled(False)
        menu.addSeparator()

        self.show_last_action = menu.addAction("Show last answer", self._on_show_last)
        self.show_last_action.setEnabled(self.pipeline is not None)
        menu.addAction("Stop speaking", self._on_stop_speaking)
        self.mute_action = menu.addAction("Mute speech")
        self.mute_action.setCheckable(True)
        self.mute_action.toggled.connect(self._on_mute)
        menu.addAction("New context", self._on_reset)
        menu.addSeparator()
        if self.cfg.overlay.enabled:
            menu.addAction("Move overlay…", lambda: self.events.put(("move_overlay", "")))
        menu.addAction("Settings…", self.open_settings)
        menu.addSeparator()
        menu.addAction("Quit gamehail", lambda: self.events.put(("quit", "")))
        menu.aboutToShow.connect(self._refresh_menu)
        self._refresh_menu()
        return menu

    def _refresh_menu(self) -> None:
        """Settings, deck keys and the control socket change these behind the menu's back."""
        for name, action in self.route_actions.items():
            on = {ch.name for ch in self.cfg.tts.channels if ch.enabled}
            channels = [c for c in self.cfg.tts.routes.get(name, []) if c in on]
            action.setText(f"{ACTIONS[name]}: spoken on {', '.join(channels) or 'nothing'}")
        self.mute_action.blockSignals(True)  # reflecting the state, not changing it
        self.mute_action.setChecked(not self.cfg.tts.enabled)
        self.mute_action.blockSignals(False)
        pinned = bool(self.pipeline and self.pipeline.pinned)
        self.show_last_action.setText("Hide last answer" if pinned else "Show last answer")

    # -- slots -------------------------------------------------------------
    def _on_activated(self, reason) -> None:
        if reason == QtWidgets.QSystemTrayIcon.ActivationReason.Trigger:
            self.open_settings()

    def _on_mute(self, muted: bool) -> None:
        if self.pipeline:
            self.pipeline.speaker.cfg.enabled = not muted
            if muted:
                self.pipeline.speaker.cancel()

    def _on_show_last(self) -> None:
        if self.pipeline:
            self.pipeline.toggle_last_answer()

    def _on_stop_speaking(self) -> None:
        if self.pipeline:
            self.pipeline.speaker.cancel()

    def _on_reset(self) -> None:
        if self.pipeline:
            self.pipeline.reset_backend()
            self.set_status("new context")

    def open_settings(self) -> None:
        if self._settings is None:
            self._settings = SettingsWindow(self.cfg, self.pipeline)
        self._settings.show()
        self._settings.raise_()
        self._settings.activateWindow()

    # -- state -------------------------------------------------------------
    def set_status(self, text: str) -> None:
        if text.startswith("»"):
            shown = f"Thinking: {text[1:].strip()}"
        elif text in ("", "idle"):
            shown = "Ready"
        else:
            shown = text[:1].upper() + text[1:]
        short = shown if len(shown) < 60 else shown[:57] + "…"
        self.status_action.setText(short)
        self.icon.setToolTip(f"gamehail: {short}")
        state = "ready"
        if text.startswith(("listening", "transcribing")):
            state = text.split()[0]
        elif text and not text.startswith("idle"):
            state = "thinking"
        self.icon.setIcon(make_icon(state))

    def notify(self, title: str, body: str) -> None:
        if self.cfg.ui.show_answers_in_tray and body:
            self.icon.showMessage(title, body, make_icon("ready"), 6000)
