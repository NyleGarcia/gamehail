"""Qt entry point: owns the event pump that feeds the overlay and the tray."""

from __future__ import annotations

import json
import logging
import signal
from queue import Empty, Queue

from PyQt6 import QtCore, QtWidgets

from ..config import Config
from . import theme
from .tray import Tray

log = logging.getLogger(__name__)


class Dispatcher(QtCore.QObject):
    """Single consumer of the pipeline event queue, running on the Qt thread."""

    def __init__(self, events: Queue, overlay=None, tray: Tray | None = None, parent=None,
                 pipeline=None):
        super().__init__(parent)
        self.events = events
        self.overlay = overlay
        self.tray = tray
        self.pipeline = pipeline
        self._answer = ""
        self._timer = QtCore.QTimer(self)
        self._timer.timeout.connect(self.drain)
        self._timer.start(50)

    def drain(self) -> None:
        while True:
            try:
                kind, payload = self.events.get_nowait()
            except Empty:
                return
            if kind == "quit":
                QtWidgets.QApplication.quit()
                return
            if kind == "answer":
                self._answer = payload
            elif kind == "append":
                self._answer += payload
            elif kind == "move_overlay" and self.pipeline is not None:
                # The move box replaces a pinned answer, so the next show-last has to
                # show it again rather than "hide" it. Done here because both the tray
                # and the control socket queue this event.
                self.pipeline.pinned = False
            if self.overlay is not None:
                self.overlay.handle(kind, payload)
            if self.tray is not None:
                if kind == "status":
                    self.tray.set_status(payload)
                elif kind == "answer" and payload:
                    self.tray.set_status("idle")
                    if self.overlay is None:
                        self.tray.notify("gamehail", payload)
                elif kind == "hide":
                    self.tray.set_status("idle")
                elif kind == "show_last" and self.overlay is None:
                    # No overlay to pin it on: a notification is the next best place.
                    last = json.loads(payload) if payload else {}
                    self.tray.notify(last.get("question") or "gamehail",
                                     last.get("answer") or "No answer yet.")


def run_ui(cfg: Config, events: Queue, pipeline=None) -> int:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    app.setApplicationName("gamehail")
    theme.apply(app)
    app.setQuitOnLastWindowClosed(False)  # closing settings must not kill the daemon

    overlay = None
    if cfg.overlay.enabled:
        from ..overlay import Overlay

        # Not recorder.active: that lags behind the "listening" event while the
        # microphone opens.
        overlay = Overlay(
            cfg.overlay, key_held=lambda: bool(pipeline is not None and pipeline._press_at),
            mic_level=(lambda: pipeline.recorder.level) if pipeline is not None else None)
        overlay.hide()
        if pipeline is not None:
            # Or the deck's Show Last Answer would "hide" what is already gone.
            overlay.dismissed.connect(lambda: setattr(pipeline, "pinned", False))

    tray = None
    if cfg.ui.tray:
        if QtWidgets.QSystemTrayIcon.isSystemTrayAvailable():
            tray = Tray(cfg, events, pipeline)
        else:
            log.warning("no system tray available on this desktop")

    # Parented to the application: an unparented QObject assigned to nothing is
    # collected as soon as this line returns, and its QTimer goes with it. That leaves
    # the event queue unpolled - no overlay, no tray updates - and, because nothing
    # Python-side ever runs during app.exec(), no signal handling either.
    dispatcher = Dispatcher(events, overlay, tray, parent=app, pipeline=pipeline)
    assert dispatcher.parent() is app

    # Python only runs signal handlers when it has the interpreter, which inside
    # app.exec() happens on the dispatcher's timer. Installing them here - after the
    # QApplication exists - means SIGTERM from `systemctl stop` quits the loop instead
    # of waiting for the kill that follows the stop timeout.
    def _quit(_signum, _frame):
        events.put(("quit", ""))

    signal.signal(signal.SIGTERM, _quit)
    signal.signal(signal.SIGINT, _quit)
    return app.exec()


def run_settings(cfg: Config) -> int:
    """Open the settings window on its own, without the daemon."""
    from .settings import SettingsWindow

    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    app.setApplicationName("gamehail")
    theme.apply(app)
    window = SettingsWindow(cfg)
    window.show()
    return app.exec()
