"""Choosing a voice by ear: the names, the list with a play button per voice, and the
samples, which only ever go to the user's own output."""

from __future__ import annotations

import logging
import re
import subprocess
import threading
from dataclasses import dataclass
from pathlib import Path

from PyQt6 import QtCore, QtGui, QtWidgets

from .. import config as cfgmod
from .. import kokoro
from ..config import TtsChannel, TtsConfig
from ..tts import Speaker
from . import theme

log = logging.getLogger(__name__)

CHAT_SINK = "openwave_chat_mix"  # what OpenWave hands to the voice app

# piper's file names do not say who is speaking. These are the voices whose speaker is
# known; anything else is listed without a gender rather than with a guess.
PIPER_GENDER = {
    "female": ("alba", "amy", "cori", "eva_k", "gosia", "hfc_female", "irina", "jenny_dioco",
               "kathleen", "kerstin", "kristin", "lessac", "paola", "ramona", "siwis",
               "southern_english_female"),
    "male": ("alan", "bryce", "carlfm", "danny", "darkman", "davefx", "denis", "dmitri",
             "faber", "gilles", "hfc_male", "joe", "john", "karlsson", "kusal", "norman",
             "northern_english_male", "reza_ibrahim", "riccardo", "ruslan", "ryan",
             "thorsten", "tom"),
}


# -- names people can read ---------------------------------------------------------


@dataclass(frozen=True)
class VoiceInfo:
    name: str
    accent: str = ""
    gender: str = ""  # "female", "male" or unknown
    engine: str = ""
    quality: str = ""  # piper only


def voice_info(path: Path | str) -> VoiceInfo:
    path = Path(path)
    if path.suffix == kokoro.SUFFIX:
        match = re.match(r"^([ab])([fm])_(\w+)$", path.stem)
        if match:
            return VoiceInfo(match[3].replace("_", " ").title(),
                             {"a": "American", "b": "British"}[match[1]],
                             {"f": "female", "m": "male"}[match[2]], "Kokoro")
        return VoiceInfo(path.stem, engine="Kokoro")
    match = re.match(r"^([a-z]{2,3})_([A-Z]{2})-(.+)-(x_low|low|medium|high)$", path.stem)
    if not match:
        return VoiceInfo(path.stem, engine="piper")
    accent = {"en_US": "American", "en_GB": "British"}.get(f"{match[1]}_{match[2]}")
    if accent is None:
        locale = QtCore.QLocale(f"{match[1]}_{match[2]}")
        accent = (f"{QtCore.QLocale.languageToString(locale.language())} "
                  f"({QtCore.QLocale.territoryToString(locale.territory())})")
    gender = next((g for g, names in PIPER_GENDER.items() if match[3] in names), "")
    name = match[3].replace("_", " ")
    return VoiceInfo(name[:1].upper() + name[1:], accent, gender, "piper",
                     match[4].replace("_", " "))


def voice_label(path: Path | str) -> str:
    """af_heart -> "Heart - US female"; en_US-joe-medium -> "Joe - US, medium (piper)"."""
    path = Path(path)
    if path.suffix == kokoro.SUFFIX:
        match = re.match(r"^([ab])([fm])_(\w+)$", path.stem)
        if match:
            region = {"a": "US", "b": "UK"}[match[1]]
            sex = {"f": "female", "m": "male"}[match[2]]
            return f"{match[3].replace('_', ' ').title()} - {region} {sex}"
    match = re.match(r"^([a-z]{2,3})_([A-Z]{2})-(.+)-(x_low|low|medium|high)$", path.stem)
    if match:
        region = {"GB": "UK"}.get(match[2], match[2])
        if match[1] != "en":
            region = f"{match[1]}-{region}"
        name = match[3].replace("_", " ")
        return f"{name[:1].upper() + name[1:]} - {region}, {match[4].replace('_', ' ')} (piper)"
    return path.stem


# -- samples -----------------------------------------------------------------------


def default_sink() -> str:
    try:
        return subprocess.run(["pactl", "get-default-sink"], capture_output=True, text=True,
                              timeout=5).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""


def own_output(channels: list[dict], routes: dict[str, list[str]], default: str,
               sinks: dict[str, str], player: str = "pw-play") -> dict | None:
    """The channel to play a sample on, or None if no output is the user's alone.

    `channels` are values as saved, `default` the desktop's default sink. A channel is
    taken to be heard by others if it plays on the chat mix, is the squad's, or is only
    used when asking for the squad; whatever else shares its output is out too.
    """
    def sink(channel: dict) -> str:
        target = channel["target"]
        # pw-play moves to the default output when the target is not there.
        if player == "aplay" or target == "default" or (sinks and target not in sinks):
            return default
        return target

    alone, squad = routes.get("ask_voice", []), routes.get("ask_broadcast", [])
    shared = [c for c in channels
              if sink(c) == CHAT_SINK or c["name"] == "squad"
              or (c["name"] in squad and c["name"] not in alone)]
    heard = {CHAT_SINK, *(sink(c) for c in shared)}
    names = {c["app_name"] for c in shared}
    own = [c for c in channels if c not in shared and sink(c) not in heard]
    own.sort(key=lambda c: c["name"] not in alone)
    if own:
        chosen = {k: own[0][k] for k in ("target", "app_name", "volume")}
    elif default not in heard:
        volume = min((c["volume"] for c in channels), default=1.0)
        chosen = {"target": "default", "app_name": "gamehail", "volume": volume}
    else:
        return None
    if chosen["app_name"] in names:  # the mixer sends streams places by this name
        chosen["app_name"] = "gamehail-preview"
    return {**chosen, "name": "preview"}


class _Sample(Speaker):
    """One phrase on one channel, on its own thread, that can be stopped at any point."""

    def __init__(self, cfg: TtsConfig, channel: TtsChannel, engine=None):
        super().__init__(cfgmod.replace(cfg, channels=[channel], enabled=True))
        self._kokoro = engine
        self.played = False

    def play(self, sentences: list[str]) -> None:
        name = self.cfg.channels[0].name

        def run():
            for sentence in sentences:
                if self._stop.is_set():
                    return
                try:
                    self._say(sentence, (name,))
                except Exception:  # noqa: BLE001 - reported as "could not play"
                    log.exception("voice sample failed")
                    return

        self._thread = threading.Thread(target=run, name="voice-sample", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()  # before the kill: a player started after it stops itself
        self.cancel()

    @property
    def busy(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    def _fallback_voice(self) -> Path | None:
        return None  # a sample in some other voice would be a lie

    def _render(self, text: str, voice: Path) -> tuple[bytes, int]:
        pcm, rate = super()._render(text, voice)
        return (b"" if self._stop.is_set() else pcm), rate

    def _feed(self, proc: subprocess.Popen, pcm: bytes) -> None:
        if self._stop.is_set():
            proc.kill()
            return
        self.played = True
        super()._feed(proc, pcm)


class Sampler(QtCore.QObject):
    """Plays one sample at a time; starting another stops the one before it."""

    changed = QtCore.pyqtSignal()  # started, stopped or finished

    def __init__(self, parent=None):
        super().__init__(parent)
        self.key: str | None = None  # what the caller asked for, while it plays
        self.error = ""
        self._sample: _Sample | None = None
        self._engine = None
        self._timer = QtCore.QTimer(self)
        self._timer.setInterval(120)
        self._timer.timeout.connect(self._poll)

    def play(self, key: str, cfg: TtsConfig, channel: TtsChannel, sentences: list[str],
             engine=None) -> bool:
        """`engine` is the daemon's loaded Kokoro, if there is one to share."""
        self.stop()
        sample = _Sample(cfg, channel, engine or self._engine)
        self.error = "" if sample.available else sample.unavailable_reason or ""
        if not self.error:
            self.key, self._sample = key, sample
            sample.play(sentences)
            self._timer.start()
        self.changed.emit()
        return not self.error

    def fail(self, why: str) -> None:
        self.stop()
        self.error = why
        self.changed.emit()

    def stop(self) -> None:
        self.error = ""
        if self._sample is not None:
            self._sample.stop()
            self._finish()

    def release(self) -> None:
        """Stop, and let go of the ~390 MB a loaded Kokoro takes."""
        self.stop()
        self._engine = None

    def _poll(self) -> None:
        if self._sample is not None and not self._sample.busy:
            if not self._sample.played:
                self.error = "this voice made no sound; the log says why"
            self._finish()

    def _finish(self) -> None:
        self._engine = self._sample._kokoro
        self._sample = self.key = None
        self._timer.stop()
        self.changed.emit()


# -- widgets -----------------------------------------------------------------------


class VoiceButton(QtWidgets.QPushButton):
    """Shows the voice in use, in the room there is; pressing it opens the list."""

    changed = QtCore.pyqtSignal()

    def __init__(self, parent=None, chars: int = 14):
        super().__init__(parent)
        self.setAutoDefault(False)
        self.value = ""
        self._label = ""
        self._note = ""
        self._chars = chars
        self.setSizePolicy(QtWidgets.QSizePolicy.Policy.Expanding,
                           QtWidgets.QSizePolicy.Policy.Fixed)

    def show_voice(self, value: str, label: str) -> None:
        changed, self.value = value != self.value, value
        self._label = label
        self.setAccessibleDescription(label)
        self.setToolTip(f"{label}\n{self._note}".strip())
        self.update()
        if changed:
            self.changed.emit()

    def set_note(self, note: str) -> None:
        self._note = note
        self.setToolTip(f"{self._label}\n{note}".strip())

    def sizeHint(self) -> QtCore.QSize:
        metrics = self.fontMetrics()
        return QtCore.QSize(metrics.averageCharWidth() * self._chars + 3 * theme.L,
                            metrics.height() + 10)

    minimumSizeHint = sizeHint

    def paintEvent(self, event) -> None:
        super().paintEvent(event)  # no text set, so just the box and its focus ring
        p = QtGui.QPainter(self)
        enabled = self.isEnabled()
        metrics, room = self.fontMetrics(), self.rect().adjusted(theme.S + 1, 0, -theme.XL, 0)
        p.setPen(QtGui.QColor(theme.TEXT if enabled else theme.OFF))
        p.drawText(room, QtCore.Qt.AlignmentFlag.AlignVCenter,
                   metrics.elidedText(self._label, QtCore.Qt.TextElideMode.ElideRight,
                                      room.width()))
        # Three lines of a list, not the arrow of a drop-down: this opens a window.
        p.setPen(QtGui.QPen(QtGui.QColor(theme.QUIET if enabled else theme.OFF), 1.4))
        x, y = self.width() - theme.XL + 5, self.height() / 2
        for dy, length in ((-4, 10), (0, 10), (4, 6)):
            p.drawLine(QtCore.QPointF(x, y + dy), QtCore.QPointF(x + length, y + dy))
        p.end()


class PlayButton(QtWidgets.QToolButton):
    """A triangle, or a square while its sample plays."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.playing = False
        side = self.fontMetrics().height() + 8
        self.setFixedSize(side, side)

    def set_playing(self, playing: bool, name: str) -> None:
        self.playing = playing
        text = f"{'Stop' if playing else 'Play'} {name}"
        self.setToolTip(text)
        self.setAccessibleName(text)
        self.update()

    def paintEvent(self, event) -> None:
        super().paintEvent(event)
        p = QtGui.QPainter(self)
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
        p.setPen(QtCore.Qt.PenStyle.NoPen)
        p.setBrush(QtGui.QColor(theme.GREEN if self.playing else theme.ACCENT))
        centre, r = QtCore.QRectF(self.rect()).center(), self.height() * 0.2
        if self.playing:
            p.drawRoundedRect(QtCore.QRectF(centre.x() - r, centre.y() - r, 2 * r, 2 * r), 1, 1)
        else:
            p.drawPolygon(QtGui.QPolygonF([
                QtCore.QPointF(centre.x() - r * 0.75, centre.y() - r * 1.15),
                QtCore.QPointF(centre.x() + r * 1.15, centre.y()),
                QtCore.QPointF(centre.x() - r * 0.75, centre.y() + r * 1.15)]))
        p.end()


class VoiceRow(QtWidgets.QWidget):
    """Play button, name, accent, gender. The columns are the same width in every row."""

    def __init__(self, info: VoiceInfo, widths: tuple[int, ...], in_use: bool, on_play):
        super().__init__()
        self.info = info
        self.play = PlayButton()
        # The list is one tab stop and Space plays its current row, instead of 37 more.
        self.play.setFocusPolicy(QtCore.Qt.FocusPolicy.NoFocus)
        self.play.set_playing(False, info.name)
        self.play.clicked.connect(on_play)
        name = QtWidgets.QLabel(info.name)
        font = name.font()
        font.setWeight(QtGui.QFont.Weight.DemiBold)
        name.setFont(font)
        self.used = QtWidgets.QLabel("In use" if in_use else info.quality)
        theme.tint(self.used, theme.ACCENT if in_use else theme.QUIET)
        accent, gender = QtWidgets.QLabel(info.accent), QtWidgets.QLabel(info.gender)
        for label, width in zip((name, accent, gender), widths):
            label.setMinimumWidth(width)
        for label in (accent, gender):
            theme.tint(label, theme.QUIET)
        layout = QtWidgets.QHBoxLayout(self)
        layout.setContentsMargins(theme.XS, 1, theme.S, 1)
        layout.setSpacing(theme.S)
        layout.addWidget(self.play)
        for label in (name, accent, gender):
            layout.addWidget(label)
        layout.addStretch(1)
        layout.addWidget(self.used)


class VoicePicker(theme.SpaceWindow, QtWidgets.QDialog):
    """Every installed voice, to hear and to choose from.

    `play(value)` starts a sample and `sampler` says what is playing. `first` is an entry
    for "no voice of its own", with the empty value.
    """

    KEY = QtCore.Qt.ItemDataRole.UserRole

    def __init__(self, installed: list[Path], current: str, title: str, sampler: Sampler,
                 play, output: str, first: str | None = None, parent=None):
        super().__init__(parent)
        self.setWindowTitle(title)
        self.sampler, self._play = sampler, play
        self._output = output
        self.chosen: str | None = None

        self.search = QtWidgets.QLineEdit()
        self.search.setPlaceholderText("Search: heart, british male, piper…")
        self.search.setClearButtonEnabled(False)
        self.search.setAccessibleName("Search voices")
        self.search.textChanged.connect(self._filter)
        self.search.installEventFilter(self)

        self.list = QtWidgets.QListWidget()
        self.list.setAccessibleName("Voices")
        self.list.setVerticalScrollMode(
            QtWidgets.QAbstractItemView.ScrollMode.ScrollPerPixel)
        self.list.setHorizontalScrollBarPolicy(
            QtCore.Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.list.installEventFilter(self)
        self.list.itemDoubleClicked.connect(self._choose)
        self.list.currentItemChanged.connect(self._describe)

        self.rows: dict[str, tuple[QtWidgets.QListWidgetItem, VoiceRow]] = {}
        self._headings: list[tuple[QtWidgets.QListWidgetItem, list[str]]] = []
        voices = [(str(p), voice_info(p)) for p in installed]
        metrics = self.fontMetrics()
        widths = tuple(max(map(metrics.horizontalAdvance, texts), default=0) + theme.XL
                       for texts in ([i.name for _, i in voices], [i.accent for _, i in voices],
                                     ["female"]))
        if first is not None:
            self._add("", VoiceInfo(first), widths, not current)
        for heading, engine in (("Kokoro, natural sound", "Kokoro"),
                                ("piper, simpler sound", "piper")):
            group = [(key, info) for key, info in voices if info.engine == engine]
            if not group:
                continue
            item = QtWidgets.QListWidgetItem(heading)
            item.setFlags(QtCore.Qt.ItemFlag.NoItemFlags)
            item.setForeground(QtGui.QColor(theme.QUIET))
            item.setFont(theme.note_font(self.font()))
            item.setSizeHint(QtCore.QSize(0, metrics.height() + theme.M))
            self.list.addItem(item)
            self._headings.append((item, [key for key, _ in group]))
            for key, info in group:
                self._add(key, info, widths, key == current)

        self.nothing = QtWidgets.QLabel("No voice matches.")
        self.nothing.hide()
        self.status = QtWidgets.QLabel()
        self.status.setWordWrap(True)
        theme.tint(self.status, theme.QUIET)
        self.use = QtWidgets.QPushButton("Use this voice")
        self.use.setDefault(True)
        self.use.clicked.connect(self._choose)
        cancel = QtWidgets.QPushButton("Cancel")
        cancel.setAutoDefault(False)
        cancel.clicked.connect(self.reject)

        buttons = QtWidgets.QHBoxLayout()
        buttons.addWidget(self.status, 1)
        buttons.addWidget(self.use)
        buttons.addWidget(cancel)
        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(theme.L, theme.L, theme.L, theme.L)
        layout.setSpacing(theme.M)
        layout.addWidget(self.search)
        layout.addWidget(self.nothing)
        layout.addWidget(self.list, 1)
        layout.addLayout(buttons)
        self.resize(max(520, metrics.averageCharWidth() * 66), max(560, metrics.height() * 30))

        if current in self.rows:
            self.list.setCurrentItem(self.rows[current][0])
        sampler.changed.connect(self._show_playing)
        self.finished.connect(sampler.stop)
        self._show_playing()
        self._describe()
        self.list.setFocus()  # Space plays at once, and typing goes to the search box

    def _add(self, key: str, info: VoiceInfo, widths, in_use: bool) -> None:
        item = QtWidgets.QListWidgetItem()
        item.setData(self.KEY, key)
        item.setData(QtCore.Qt.ItemDataRole.AccessibleTextRole, ", ".join(
            filter(None, (info.name, info.accent, info.gender, info.engine,
                          "in use" if in_use else ""))))
        row = VoiceRow(info, widths, in_use, lambda: self.toggle(key))
        item.setSizeHint(QtCore.QSize(0, row.sizeHint().height()))
        self.list.addItem(item)
        self.list.setItemWidget(item, row)
        self.rows[key] = (item, row)

    def showEvent(self, event) -> None:
        super().showEvent(event)
        item = self.list.currentItem()
        if item is not None:  # only now has the list its real height
            self.list.scrollToItem(item, QtWidgets.QAbstractItemView.ScrollHint.PositionAtCenter)

    # -- choosing ----------------------------------------------------------
    def current_key(self) -> str | None:
        item = self.list.currentItem()
        return None if item is None or item.isHidden() else item.data(self.KEY)

    def _choose(self, *_args) -> None:
        key = self.current_key()
        if key is not None:
            self.chosen = key
            self.accept()

    def _describe(self, *_args) -> None:
        self.use.setEnabled(self.current_key() is not None)

    def _filter(self, text: str) -> None:
        """Every word has to start a word of the voice: "male" does not find "female"."""
        wanted = text.lower().split()
        shown = []
        for key, (item, row) in self.rows.items():
            i = row.info
            words = re.split(r"[\s()]+", " ".join(
                (i.name, i.accent, i.gender, i.engine, i.quality,
                 {"American": "us", "British": "uk"}.get(i.accent, ""))).lower())
            hit = all(any(word.startswith(w) for word in words) for w in wanted)
            item.setHidden(not hit)
            if hit:
                shown.append(key)
        for heading, keys in self._headings:
            heading.setHidden(not set(keys) & set(shown))
        self.nothing.setVisible(not shown)
        if shown and self.current_key() is None:
            self.list.setCurrentItem(self.rows[shown[0]][0])
        self._describe()

    def eventFilter(self, watched, event) -> bool:
        if event.type() == QtCore.QEvent.Type.KeyPress:
            key = event.key()
            if watched is self.search and key in (QtCore.Qt.Key.Key_Down, QtCore.Qt.Key.Key_Up):
                self.list.setFocus()
                QtWidgets.QApplication.sendEvent(self.list, event)
                return True
            if watched is self.list and key == QtCore.Qt.Key.Key_Space:
                if self.current_key() is not None:
                    self.toggle(self.current_key())
                return True
            if watched is self.list and event.text().isalnum():
                self.search.setFocus()
                QtWidgets.QApplication.sendEvent(self.search, event)
                return True
        return super().eventFilter(watched, event)

    # -- hearing -----------------------------------------------------------
    def toggle(self, key: str) -> None:
        self.list.setCurrentItem(self.rows[key][0])
        if self.sampler.key == key:
            self.sampler.stop()
        else:
            self._play(key)

    def _show_playing(self) -> None:
        for key, (_item, row) in self.rows.items():
            playing = self.sampler.key == key
            if playing != row.play.playing:
                row.play.set_playing(playing, row.info.name)
        if self.sampler.key in self.rows:
            name = self.rows[self.sampler.key][1].info.name
            self.status.setText(f"Playing {name} on {self._output}.")
        elif self.sampler.error:
            self.status.setText(f"Cannot play: {self.sampler.error}.")
        else:
            self.status.setText(f"Space plays a sample on {self._output}.")
