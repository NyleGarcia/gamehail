"""Qt entry points, and the event pump that feeds the overlay and the tray.

The same UI runs in two places: inside the Python daemon (`gamehail run`) and as a process
of its own attached to an engine over the control socket (`gamehail ui`). Which one it is
is the :class:`~gamehail.engine_client.EngineClient` it is given.
"""

from __future__ import annotations

import json
import logging
import signal
from queue import Empty, Queue

from PyQt6 import QtCore, QtWidgets

from ..config import Config
from ..engine_client import EngineClient, EngineError, NoEngine, SocketEngine
from . import theme
from .jobs import Jobs
from .tray import Tray

log = logging.getLogger(__name__)

INCOMPATIBLE = ("The Python gamehail is running. It has its own overlay and tray icon, so "
                "this one is closing.")


class Dispatcher(QtCore.QObject):
    """Single consumer of the engine's event queue, running on the Qt thread."""

    engine_changed = QtCore.pyqtSignal(str)  # "online", "offline", "stalled", "incompatible"
    config_changed = QtCore.pyqtSignal()  # the UI's config object has the new values

    def __init__(self, events: Queue, overlay=None, tray: Tray | None = None, parent=None,
                 engine: EngineClient | None = None, cfg: Config | None = None):
        super().__init__(parent)
        self.events = events
        self.overlay = overlay
        self.tray = tray
        self.engine = engine
        self.cfg = cfg
        self._corner = cfg.overlay.corner if cfg is not None else ""
        self._answer = ""
        if overlay is not None and engine is not None:
            # Right-clicked away. Or the deck's Show Last Answer would "hide" what is
            # already gone. Through Jobs: with a socket in between, this takes a reply.
            jobs = Jobs(engine, self)
            overlay.dismissed.connect(lambda: jobs.call(engine.overlay_dismissed))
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
            elif kind == "move_overlay" and self.engine is not None:
                # The move box replaces a pinned answer, so the next show-last has to
                # show it again rather than "hide" it. Done here because both the tray
                # and the control socket queue this event.
                self.engine.overlay_moved()
            elif kind == "changed":
                self._changed(payload)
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
            if kind == "engine":
                self.engine_changed.emit(payload)
                if payload == "incompatible":
                    self._stand_down()

    def _changed(self, what: str) -> None:
        """Settings, mute or game: some state other than the question's is new."""
        if what == "config" and self.engine is not None and self.cfg is not None:
            self.engine.sync_config(self.cfg)
            corner, self._corner = self._corner, self.cfg.overlay.corner
            if self.overlay is not None:
                self.overlay.handle("overlay_config",
                                    "corner" if corner != self._corner else "")
            self.config_changed.emit()
        if self.tray is not None:
            self.tray.refresh()

    def _stand_down(self) -> None:
        log.warning(INCOMPATIBLE)
        if self.tray is not None:
            self.tray.tell(INCOMPATIBLE)
        # Not at once: the notification is still on its way to the desktop.
        QtCore.QTimer.singleShot(1500, QtWidgets.QApplication.quit)


class Hotkeys:
    """Keyboard and joystick keys for an engine in another process.

    The Python pipeline has its own listener. `gamehaild` leaves the keys to an attached UI
    and may read them itself when there is none, so a press counts here only while this UI
    is attached: otherwise one press would ask twice.
    """

    def __init__(self, cfg: Config, engine: EngineClient):
        self.cfg, self.engine = cfg, engine
        self._listener = None
        self._bound = None  # the settings the listener was started with
        self._held: set[str] = set()

    def sync(self) -> None:
        """Start, stop or rebind to match the configuration."""
        from ..config import replace
        from ..hotkeys import HotkeyListener

        wanted = replace(self.cfg.hotkeys) if self.cfg.hotkeys.enabled else None
        if wanted == self._bound:
            return
        self.stop()
        if wanted is not None:
            self._listener, self._bound = HotkeyListener(wanted, self._send), wanted
            self._listener.start()

    def stop(self) -> None:
        if self._listener is not None:
            self._listener.stop()
        self._listener = self._bound = None
        for action in list(self._held):  # or the engine would go on recording
            self._send(action, False)

    def _send(self, action: str, pressed: bool) -> None:
        """On the listener's thread, which has nothing else to do while this waits."""
        if pressed:
            if not self.engine.connected:
                return
            self._held.add(action)
        elif action in self._held:
            self._held.discard(action)
        else:
            return
        try:
            self.engine.trigger(action, pressed)
        except EngineError as exc:
            log.warning("%s key: %s", action, exc)


def _application() -> QtWidgets.QApplication:
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    app.setApplicationName("gamehail")
    theme.apply(app)
    return app


def _quit_on_signals(events: Queue) -> None:
    """Python only runs signal handlers when it has the interpreter, which inside
    app.exec() happens on the dispatcher's timer. Installing them after the QApplication
    exists means SIGTERM from `systemctl stop` quits the loop instead of waiting for the
    kill that follows the stop timeout."""
    def _quit(_signum, _frame):
        events.put(("quit", ""))

    signal.signal(signal.SIGTERM, _quit)
    signal.signal(signal.SIGINT, _quit)


def run_ui(cfg: Config, engine: EngineClient) -> int:
    app = _application()
    app.setQuitOnLastWindowClosed(False)  # closing settings must not kill the daemon

    overlay = None
    if cfg.overlay.enabled:
        from ..overlay import Overlay

        overlay = Overlay(cfg.overlay, key_held=engine.key_held, mic_level=engine.mic_level)
        overlay.hide()

    tray = None
    if cfg.ui.tray:
        if QtWidgets.QSystemTrayIcon.isSystemTrayAvailable():
            tray = Tray(cfg, engine)
        else:
            log.warning("no system tray available on this desktop")

    # Parented to the application: an unparented QObject assigned to nothing is
    # collected as soon as this line returns, and its QTimer goes with it. That leaves
    # the event queue unpolled - no overlay, no tray updates - and, because nothing
    # Python-side ever runs during app.exec(), no signal handling either.
    dispatcher = Dispatcher(engine.events, overlay, tray, parent=app, engine=engine, cfg=cfg)
    assert dispatcher.parent() is app
    hotkeys = None if engine.in_process else Hotkeys(cfg, engine)
    if tray is not None:
        dispatcher.engine_changed.connect(tray.set_engine)
        dispatcher.config_changed.connect(tray.config_changed)
    if hotkeys is not None:
        hotkeys.sync()
        dispatcher.config_changed.connect(hotkeys.sync)

    _quit_on_signals(engine.events)
    engine.start()
    try:
        return app.exec()
    finally:
        if hotkeys is not None:
            hotkeys.stop()
        engine.close()


def run_settings(cfg: Config) -> int:
    """Open the settings window on its own: attached to a running `gamehaild`, or else
    working on the files alone."""
    from .settings import SettingsWindow

    app = _application()
    engine: EngineClient = SocketEngine()
    try:
        attach = int(engine.request({"cmd": "status"}, timeout=1.0).get("protocol") or 1) >= 2
    except EngineError:
        attach = False
    if not attach:  # nothing there, or the Python daemon, which cannot be told to reload
        engine = NoEngine(cfg)
    window = SettingsWindow(cfg, engine)
    dispatcher = Dispatcher(engine.events, parent=app, engine=engine, cfg=cfg)
    dispatcher.engine_changed.connect(window.set_engine)
    window.show()
    _quit_on_signals(engine.events)
    engine.start()
    try:
        return app.exec()
    finally:
        engine.close()
