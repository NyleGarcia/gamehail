"""System tray icon: status at a glance, quick toggles, and a way into settings."""

from __future__ import annotations

import logging
import threading

from PyQt6 import QtCore, QtGui, QtWidgets

from ..config import Config
from ..engine_client import EngineClient
from ..overlay import draw_glyph
from . import theme
from .jobs import Jobs, explain
from .settings import ACTIONS, SettingsWindow

log = logging.getLogger(__name__)

# What the menu and the tooltip say while there is no engine to talk to.
AWAY = {
    "offline": "The engine is not running; waiting for it",
    "stalled": "The engine is not answering",
    "incompatible": "The Python gamehail is running instead",
}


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

    def __init__(self, cfg: Config, engine: EngineClient, parent=None):
        super().__init__(parent)
        self.cfg = cfg
        self.engine = engine
        self._jobs = Jobs(engine, self)
        self._away = ""  # why there is no engine, a key of AWAY
        self._asking = False
        self._settings: SettingsWindow | None = None

        self.icon = QtWidgets.QSystemTrayIcon(make_icon("ready"))
        self.icon.setToolTip("gamehail: Ready")
        self.icon.activated.connect(self._on_activated)
        self.icon.setContextMenu(self._menu())
        self.icon.show()
        if not engine.connected:
            self._show("error", "Connecting to the engine")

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
        stop = menu.addAction("Stop speaking", self._on_stop_speaking)
        self.mute_action = menu.addAction("Mute speech")
        self.mute_action.setCheckable(True)
        self.mute_action.toggled.connect(self._on_mute)
        reset = menu.addAction("New context", self._on_reset)
        self._engine_actions = (self.show_last_action, stop, self.mute_action, reset)
        menu.addSeparator()
        if self.cfg.overlay.enabled:
            menu.addAction("Move overlay…", lambda: self._ask(self.engine.move_overlay))
        menu.addAction("Settings…", self.open_settings)
        menu.addSeparator()
        menu.addAction("Quit gamehail", self._on_quit)
        menu.aboutToShow.connect(self.refresh)
        self._paint_menu()
        return menu

    def refresh(self) -> None:
        """Settings, deck keys and the control socket change what the menu shows behind its
        back. It opens with what is known and corrects itself when the engine answers."""
        self._paint_menu()
        if self._asking or not self.engine.connected:
            return
        self._asking = True

        def answered(_status) -> None:
            self._asking = False
            self._paint_menu()

        self._jobs.call(self.engine.refresh, answered, answered)

    def _paint_menu(self) -> None:
        status = self.engine.status()
        for name, action in self.route_actions.items():
            channels = [c for c in status.routes.get(name, []) if c in status.channels]
            action.setVisible(self.engine.connected)
            action.setText(f"{ACTIONS[name]}: spoken on {', '.join(channels) or 'nothing'}")
        self.mute_action.blockSignals(True)  # reflecting the state, not changing it
        self.mute_action.setChecked(status.muted)
        self.mute_action.blockSignals(False)
        self.show_last_action.setText("Hide last answer" if status.pinned
                                      else "Show last answer")
        for action in self._engine_actions:
            action.setEnabled(self.engine.connected)

    # -- slots -------------------------------------------------------------
    def _on_activated(self, reason) -> None:
        if reason == QtWidgets.QSystemTrayIcon.ActivationReason.Trigger:
            self.open_settings()

    def _ask(self, job, done=None) -> None:
        self._jobs.call(job, done, self._could_not)

    def _could_not(self, exc: Exception) -> None:
        self.tell(f"That did not work: {explain(exc)}.")
        self.refresh()  # a tick that did not take goes back

    def _on_mute(self, muted: bool) -> None:
        self._ask(lambda: self.engine.set_muted(muted), lambda _: self.refresh())

    def _on_show_last(self) -> None:
        self._ask(self.engine.toggle_last_answer)

    def _on_stop_speaking(self) -> None:
        self._ask(self.engine.stop_speaking)

    def _on_quit(self) -> None:
        # Not behind the other calls: quitting is what one tries when those hang.
        threading.Thread(target=self.engine.quit, name="quit", daemon=True).start()

    def _on_reset(self) -> None:
        self._ask(self.engine.reset, lambda _: self.set_status("new context"))

    def open_settings(self) -> None:
        if self._settings is not None and self._settings.discarded:
            self._settings.deleteLater()  # it still shows what was not to be saved
            self._settings = None
        if self._settings is None:
            self._settings = SettingsWindow(self.cfg, self.engine)
        self._settings.show()
        self._settings.raise_()
        self._settings.activateWindow()

    # -- state -------------------------------------------------------------
    def set_engine(self, state: str) -> None:
        """The connection to the engine came or went (`engine` events)."""
        self._away = "" if state == "online" else state
        if self._away:
            self._show("error", AWAY.get(state, state))
        else:
            self.set_status(self.engine.status().state)
        self.refresh()
        if self._settings is not None:
            self._settings.set_engine(state)

    def config_changed(self) -> None:
        """A closed settings window still holds the old values: make a new one next time."""
        if self._settings is not None and not self._settings.isVisible():
            self._settings.deleteLater()
            self._settings = None

    def set_status(self, text: str) -> None:
        if self._away:
            return  # that there is no engine matters more than what it last did
        if text.startswith("»"):
            shown = f"Thinking: {text[1:].strip()}"
        elif text in ("", "idle"):
            shown = "Ready"
        else:
            shown = text[:1].upper() + text[1:]
        state = "ready"
        if text.startswith(("listening", "transcribing")):
            state = text.split()[0]
        elif text and not text.startswith("idle"):
            state = "thinking"
        self._show(state, shown)

    def _show(self, icon: str, text: str) -> None:
        short = text if len(text) < 60 else text[:57] + "…"
        self.status_action.setText(short)
        self.icon.setToolTip(f"gamehail: {short}")
        self.icon.setIcon(make_icon(icon))

    def tell(self, text: str) -> None:
        """Something about gamehail itself, which is said whatever the answers do."""
        self.icon.showMessage("gamehail", text, make_icon("error"), 6000)

    def notify(self, title: str, body: str) -> None:
        if self.cfg.ui.show_answers_in_tray and body:
            self.icon.showMessage(title, body, make_icon("ready"), 6000)
