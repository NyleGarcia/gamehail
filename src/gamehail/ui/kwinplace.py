"""Keep where the overlay windows were dragged to, across logins.

A Wayland client is never told where its windows are, so KWin rules remember the places
(scripts/install-kwin-rule.sh). KWin 6.8 holds what it remembers in memory only: after a
login, or whenever the rules are read again, the windows are back in the middle. So after
a drag KWin is asked for the places, by a small script that answers over D-Bus, and they
are written into the rules, where KWin finds them the next time it reads them.

Elsewhere than on KWin's Wayland session this does nothing.
"""

from __future__ import annotations

import json
import logging
import os
import re
import tempfile

from PyQt6 import QtCore, QtDBus, QtGui

log = logging.getLogger(__name__)

TITLES = ("gamehail-overlay", "gamehail-info-card")  # the rules have the same names
SERVICE, SCRIPTING = "org.kde.KWin", "org.kde.kwin.Scripting"
SETTLE_MS = 400  # a drop is reported a little before the window is at rest

SCRIPT = """
const places = {};
for (const w of workspace.windowList())
  if (%s.includes(String(w.caption)))
    places[w.caption] = [Math.round(w.frameGeometry.x), Math.round(w.frameGeometry.y)];
callDBus(%s, "/", "dev.gamehail.Places", "placed", JSON.stringify(places));
"""


def commands(places: str) -> list[list[str]]:
    """What writes the places KWin sent into its rules."""
    try:
        found = json.loads(places)
    except ValueError:
        return []
    if not isinstance(found, dict):
        return []
    return [["kwriteconfig6", "--file", "kwinrulesrc", "--group", title, "--key", "position",
             f"{at[0]},{at[1]}"]
            for title, at in found.items()
            if title in TITLES and isinstance(at, list) and len(at) == 2
            and all(isinstance(n, int) for n in at)]


class Keeper(QtCore.QObject):
    """`save()` after a drag; the rest happens by itself."""

    def __init__(self, parent: QtCore.QObject | None = None):
        super().__init__(parent)
        self._timer = QtCore.QTimer(self)
        self._timer.setSingleShot(True)
        self._timer.setInterval(SETTLE_MS)
        self._timer.timeout.connect(self._ask)
        self._bus = QtDBus.QDBusConnection.sessionBus()
        self._listening = False

    def save(self) -> None:
        if (QtGui.QGuiApplication.platformName().startswith("wayland")
                and "KDE" in os.environ.get("XDG_CURRENT_DESKTOP", "")):
            self._timer.start()

    @QtCore.pyqtSlot(str)
    def placed(self, places: str) -> None:
        for program, *arguments in commands(places):
            QtCore.QProcess.startDetached(program, arguments)

    def _ask(self) -> None:
        if not self._listening:
            self._listening = self._bus.registerObject(
                "/", "dev.gamehail.Places", self,
                QtDBus.QDBusConnection.RegisterOption.ExportAllSlots)
        name = self._bus.baseService()
        if not self._listening or not re.fullmatch(r":[\d.]+", name):
            log.debug("the overlay's place is not kept: no session bus")
            return
        with tempfile.NamedTemporaryFile("w", suffix=".js", prefix="gamehail-place-",
                                         delete=False) as file:
            file.write(SCRIPT % (json.dumps(TITLES), json.dumps(name)))
        plugin = os.path.basename(file.name)
        scripting = QtDBus.QDBusInterface(SERVICE, "/Scripting", SCRIPTING, self._bus)
        scripting.setTimeout(1000)
        reply = scripting.call("loadScript", file.name, plugin).arguments()
        if reply and isinstance(reply[0], int) and reply[0] >= 0:
            script = QtDBus.QDBusInterface(SERVICE, f"/Scripting/Script{reply[0]}",
                                           "org.kde.kwin.Script", self._bus)
            script.setTimeout(1000)
            script.call("run")
        else:
            log.debug("the overlay's place is not kept: KWin took no script")
        # KWin reads the file when it runs the script, which may be after `run` returns.
        QtCore.QTimer.singleShot(2000, lambda: self._forget(scripting, plugin, file.name))

    @staticmethod
    def _forget(scripting: QtDBus.QDBusInterface, plugin: str, path: str) -> None:
        scripting.asyncCall("unloadScript", plugin)
        try:
            os.unlink(path)
        except OSError:
            pass
