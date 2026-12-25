"""Settings window: microphone, output channels, routes, assistant, advanced and overlay.

Edits are written back into the config file with `config.save_patch`, which merges into
whatever else is in the file, and then the engine is told to read the files again. Audio and
overlay changes apply immediately; model and effort take effect on the next context; a few
need a restart, and the window says which after saving.

The microphones, the microphone test and every spoken sample are the engine's, asked for
through an :class:`~gamehail.engine_client.EngineClient` and never waited for on the Qt
thread. With no engine to attach to (`NoEngine`) the window still edits the files.

How it looks is decided in `theme`, voices are chosen and heard in `voicepicker`, and
`advancedtab` holds what the player adds for a game.
"""

from __future__ import annotations

import json
import logging
import subprocess
import threading
from pathlib import Path

from PyQt6 import QtCore, QtGui, QtWidgets

from .. import config as cfgmod
from .. import gamemodules
from .. import voices as voicelib
from ..config import BackendConfig, Config, OverlayConfig, TtsChannel
from ..engine_client import EngineClient, EngineOffline, InputDevice, MicResult, NoEngine, Reloaded
from ..outputs import default_sink, heard_by_others
from ..overlay import Panel
from . import theme
from .advancedtab import AdvancedTab, in_words
from .jobs import Jobs, explain
from .voicepicker import (Sampler, VoiceButton, VoicePicker, own_output, voice_info,
                          voice_label)
from .widgets import hint, later, row_of, say, sentence

log = logging.getLogger(__name__)

# Config name -> what the user is choosing. The wording follows the deck plugin's.
ACTIONS = {
    "ask_voice": "Ask",
    "ask_screen": "Ask with a screenshot",
    "ask_broadcast": "Ask for the squad",
}
MODES = {
    "persistent": "Keep one session running (fast follow-ups)",
    "oneshot": "Start fresh for every question",
}
CORNERS = {
    "top-right": "Top right",
    "top-left": "Top left",
    "bottom-right": "Bottom right",
    "bottom-left": "Bottom left",
}
# What `reload` says only a restart of the engine applies, in the window's words.
RESTART_KEYS = {"hotkeys.enabled": "hotkeys", "backend.mode": "session"}
MIC_TEST_S = 3.0
# The pages for OBS (docs/cards.md): what each shows, its path, and the size it is made for.
OBS_PAGES = (("Answer and card", "all", 720, 900), ("Answer only", "answer", 720, 300),
             ("Card only", "card", 500, 700))


# -- names people can read ---------------------------------------------------------


def key_label(code: str) -> str:
    """KEY_F13 -> "F13"; BTN_TRIGGER_HAPPY5 -> "Trigger Happy5"."""
    if code.startswith("BTN_"):
        return code[4:].replace("_", " ").title()
    return code.removeprefix("KEY_").replace("_", " ").capitalize() if code else "not set"


def pipewire_sinks() -> dict[str, str]:
    """Sink node name -> the description the desktop's volume control shows."""
    try:
        out = subprocess.run(
            ["pactl", "-f", "json", "list", "sinks"],
            capture_output=True, text=True, timeout=10,
        ).stdout
        return {s["name"]: s.get("description") or s["name"] for s in json.loads(out)}
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as exc:
        log.warning("could not list sinks: %s", exc)
        return {}


# -- widget helpers ----------------------------------------------------------------


def select(combo: QtWidgets.QComboBox, value: str, missing: str = "{}") -> None:
    """Select the entry whose data is `value`, adding it if it is not listed.

    A configured value that is not available right now (an unplugged microphone, a
    deleted voice) has to stay selected, or Save would silently replace it.
    """
    index = combo.findData(value)
    if index < 0:
        combo.addItem(missing.format(value), value)
        index = combo.count() - 1
    combo.setCurrentIndex(index)


def show_voice(button: VoiceButton, installed: list[Path], value: str,
               first: str = "") -> None:
    """Show `value` on the button; `first` is what an empty one means."""
    if not value:
        button.show_voice("", first)
    elif any(str(path) == value for path in installed):
        button.show_voice(value, voice_label(value))
    else:
        button.show_voice(value, f"{voice_label(value)} (missing)")


def shrinkable(combo: QtWidgets.QComboBox, chars: int = 14) -> QtWidgets.QComboBox:
    """Let a combo box be narrower than its longest entry, so the window can be too."""
    combo.setSizeAdjustPolicy(
        QtWidgets.QComboBox.SizeAdjustPolicy.AdjustToMinimumContentsLengthWithIcon)
    combo.setMinimumContentsLength(chars)
    return combo


class Form(QtWidgets.QGridLayout):
    """Label and field rows. QFormLayout reserves the height a wrapped label would need
    at a narrower width, which leaves gaps around every note."""

    def __init__(self, parent=None):
        super().__init__(*([parent] if parent is not None else []))
        self.setColumnStretch(1, 1)
        self.setHorizontalSpacing(theme.L)
        self.setVerticalSpacing(theme.S)

    def add(self, text: str, field: QtWidgets.QWidget | QtWidgets.QLayout) -> None:
        row = self.rowCount()
        if text:
            label = QtWidgets.QLabel(text)
            self.addWidget(label, row, 0)
            target = field if isinstance(field, QtWidgets.QWidget) else field.itemAt(0).widget()
            label.setBuddy(target)
            target.setAccessibleName(text)
        if isinstance(field, QtWidgets.QWidget):
            self.addWidget(field, row, 1)
        else:
            self.addLayout(field, row, 1)


def readout(text: str) -> QtWidgets.QLabel:
    """A number beside its control, right-aligned so the digits stay in place."""
    label = QtWidgets.QLabel(text)
    label.setFont(theme.tabular(label.font()))
    label.setAlignment(QtCore.Qt.AlignmentFlag.AlignRight
                       | QtCore.Qt.AlignmentFlag.AlignVCenter)
    return label


def percent_slider(value: int, low: int, high: int) -> tuple[QtWidgets.QSlider,
                                                             QtWidgets.QLabel]:
    slider = QtWidgets.QSlider(QtCore.Qt.Orientation.Horizontal)
    slider.setRange(min(low, value), max(high, value))
    slider.setValue(value)
    label = readout(f"{value}%")
    label.setMinimumWidth(label.fontMetrics().horizontalAdvance("100%") + 4)
    slider.valueChanged.connect(lambda v: label.setText(f"{v}%"))
    return slider, label


def spin(value: int, low: int, high: int, suffix: str, step: int = 1) -> QtWidgets.QSpinBox:
    """A spin box whose range always admits the configured value."""
    box = QtWidgets.QSpinBox()
    box.setRange(min(low, value), max(high, value))
    box.setSingleStep(step)
    box.setSuffix(suffix)
    box.setValue(value)
    return box


class ChannelRow:
    """One output channel: where it goes, how loud, and a button to prove it works.

    Its widgets are cells of the shared grid, so the column headers line up.
    """

    HEADERS = ("Channel", "Plays on", "Volume", "", "Voice", "Name in mixer", "")

    def __init__(self, channel: TtsChannel, sinks: dict[str, str], on_test,
                 on_choose_voice, installed: list[Path]):
        self.channel = channel

        self.enabled = QtWidgets.QCheckBox(channel.name)
        self.enabled.setChecked(channel.enabled)

        self.target = shrinkable(QtWidgets.QComboBox(), 12)
        self.target.setEditable(True)
        self.target.setInsertPolicy(QtWidgets.QComboBox.InsertPolicy.NoInsert)
        self.target.addItem("Default output", "default")
        for name, description in sinks.items():
            self.target.addItem(description, name)
            self.target.setItemData(self.target.count() - 1, name,
                                    QtCore.Qt.ItemDataRole.ToolTipRole)
        select(self.target, channel.target)
        self.target.lineEdit().setCursorPosition(0)  # show the start of a long name
        self.target.setToolTip("Pick an output, or type a PipeWire node name.")

        self.volume, self.vol_label = percent_slider(round(channel.volume * 100), 0, 100)
        self.volume.setMinimumWidth(70)

        self.voice = VoiceButton()
        self.voice.set_note("Give the squad's channel a different voice and you can tell "
                            "the two apart.")
        self.voice.setAccessibleName(f"Voice of {channel.name}")
        self.refresh_voices(installed, str(channel.voice_model or ""))
        self.voice.clicked.connect(lambda: on_choose_voice(self))

        self.app_name = QtWidgets.QLineEdit(channel.app_name)
        self.app_name.setMinimumWidth(110)
        self.app_name.setCursorPosition(0)
        self.app_name.setToolTip(
            "What this channel is called in OpenWave and the volume mixer\n"
            "(the PipeWire application.name of its audio).")

        self.test = QtWidgets.QPushButton("Test")
        self.test.setToolTip("Speaks a test phrase here now. If others can hear this "
                             "output, they hear the test too.")
        self.test.clicked.connect(lambda: on_test(self.values()))

    def add_to(self, grid: QtWidgets.QGridLayout, row: int) -> None:
        for column, widget in enumerate((self.enabled, self.target, self.volume,
                                         self.vol_label, self.voice, self.app_name,
                                         self.test)):
            grid.addWidget(widget, row, column)

    def target_name(self) -> str:
        text = self.target.currentText().strip()
        index = self.target.currentIndex()
        if index >= 0 and text == self.target.itemText(index):
            return self.target.itemData(index)
        index = self.target.findText(text)
        return self.target.itemData(index) if index >= 0 else text or "default"

    def values(self) -> dict:
        chosen = self.voice.value
        return {
            "name": self.channel.name,
            "target": self.target_name(),
            "app_name": self.app_name.text().strip() or "gamehail",
            "volume": round(self.volume.value() / 100, 2),
            "enabled": self.enabled.isChecked(),
            **({"voice_model": chosen} if chosen else {}),
        }

    def refresh_voices(self, installed: list[Path], current: str | None = None) -> None:
        show_voice(self.voice, installed, self.voice.value if current is None else current,
                   first="Default voice")


class OverlayPreview(QtWidgets.QWidget):
    """The real overlay panel over a scene that is half bright, half dark."""

    MARGIN = 14

    def __init__(self, parent=None):
        super().__init__(parent)
        self._image = QtGui.QPixmap()
        self.setMinimumHeight(110)
        self.setAccessibleName("Overlay preview")

    def show_config(self, cfg: OverlayConfig) -> None:
        panel = Panel(cfg)
        panel.setAttribute(QtCore.Qt.WidgetAttribute.WA_TranslucentBackground)
        panel.set_content("answer", "where can I sell laranite",
                          "Area18 pays the most right now, 3,120 aUEC per unit. "
                          "Lorville is closer and pays 2,980.")
        panel.resize(cfg.width, panel.fit(cfg.width))
        ratio = self.devicePixelRatioF()
        self._image = QtGui.QPixmap(panel.size() * ratio)
        self._image.setDevicePixelRatio(ratio)
        self._image.fill(QtCore.Qt.GlobalColor.transparent)
        panel.render(self._image, flags=QtWidgets.QWidget.RenderFlag.DrawChildren)
        self.setFixedHeight(min(260, max(110, panel.height() + 2 * self.MARGIN)))
        self.update()

    def scale(self) -> float:
        size = self._image.deviceIndependentSize()
        if size.isEmpty():
            return 1.0
        return min(1.0, (self.width() - 2 * self.MARGIN) / size.width(),
                   (self.height() - 2 * self.MARGIN) / size.height())

    def paintEvent(self, _event) -> None:
        p = QtGui.QPainter(self)
        p.setRenderHint(QtGui.QPainter.RenderHint.SmoothPixmapTransform)
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
        frame = QtGui.QPainterPath()
        frame.addRoundedRect(QtCore.QRectF(self.rect()), theme.RADIUS_CONTROL,
                             theme.RADIUS_CONTROL)
        p.setClipPath(frame)
        half = self.width() // 2
        p.fillRect(0, 0, half, self.height(), QtGui.QColor("#f2efe6"))
        p.fillRect(half, 0, self.width() - half, self.height(), QtGui.QColor("#05070b"))
        size = self._image.deviceIndependentSize() * self.scale()
        p.drawPixmap(
            QtCore.QRectF((self.width() - size.width()) / 2,
                          (self.height() - size.height()) / 2, size.width(), size.height()),
            self._image, QtCore.QRectF(self._image.rect()))
        p.end()


class SettingsWindow(theme.SpaceWindow, QtWidgets.QWidget):
    def __init__(self, cfg: Config, engine: EngineClient | None = None, parent=None):
        super().__init__(parent)
        self.cfg = cfg
        self.engine = engine or NoEngine(cfg)
        self._jobs = Jobs(self.engine, self)
        self.setWindowTitle("gamehail settings")
        # The running game module writes its own model and effort into cfg.backend, so
        # that is not what the user configured. Read the user's values from the files.
        self._backend = self._configured_backend()
        self._modules = gamemodules.discover()
        self._detected = gamemodules.detect(self._modules)

        self.sampler = Sampler(self.engine, self)
        self._diverted = ""  # the channel being tested, if the test plays elsewhere
        self.sampler.changed.connect(self._show_sampling)

        self.tabs = QtWidgets.QTabWidget()
        self.tabs.addTab(self._scrolled(self._audio_tab()), "Audio")
        self.tabs.addTab(self._scrolled(self._assistant_tab()), "Assistant")
        self.advanced = AdvancedTab(self.cfg, self.engine, self._jobs)
        self.advanced.choose_game.connect(self._go_to_game)
        area = self._scrolled(self.advanced)
        self.advanced.watch(area.viewport())
        self.tabs.addTab(area, "Advanced")
        self.tabs.addTab(self._scrolled(self._overlay_tab()), "Overlay")
        self.game.currentIndexChanged.connect(self._show_game)
        self._show_game()

        self.status = QtWidgets.QLabel("")
        self.status.setWordWrap(True)
        base = self.cfg.path or cfgmod.DEFAULT_CONFIG_PATH
        save = QtWidgets.QPushButton("Save")
        save.setDefault(True)
        save.setToolTip(
            f"Writes {cfgmod.local_path_for(base).name}, which is read on top of "
            f"{base.name} (profile {self.cfg.profile}).\nYour own file is not touched.")
        save.clicked.connect(self.save)
        close = QtWidgets.QPushButton("Close")
        close.clicked.connect(self._close)

        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(theme.L, theme.M, theme.L, theme.L)
        layout.setSpacing(theme.M)
        layout.addWidget(self.tabs)
        layout.addLayout(row_of(self.status, save, close))
        self.resize(880, 780)
        self.discarded = False  # closed without saving: what is on screen is void
        self._on_file = self._patch()
        self.set_engine("online" if self.engine.connected else "offline")

    def set_engine(self, state: str) -> None:
        """The engine came or went: what only it can do follows."""
        here = self.engine.connected
        self.advanced.set_engine(state)
        self.move_overlay.setEnabled(here and self.cfg.overlay.enabled)
        self.move_note.setVisible(not here)
        self._show_obs()
        if here or self.engine.in_process:
            self._jobs.call(self.engine.input_devices, self._list_mics)

    def showEvent(self, event) -> None:
        super().showEvent(event)
        if not event.spontaneous():
            self._detect()

    def hideEvent(self, event) -> None:
        super().hideEvent(event)
        if not event.spontaneous():  # closed, not minimised
            self.sampler.release()
            self.advanced.stop_trying()

    def changeEvent(self, event) -> None:
        super().changeEvent(event)
        if event.type() == QtCore.QEvent.Type.ActivationChange and self.isActiveWindow():
            self.advanced.look_again()  # back from the file manager, perhaps

    # -- closing -----------------------------------------------------------
    def closeEvent(self, event) -> None:
        """Ask only when it is the user who closes the window. The application closes its
        windows too when it quits, and a question then would keep a stopped service alive."""
        if event.spontaneous() and not self._may_close():
            event.ignore()
        else:
            event.accept()

    def _close(self) -> None:
        if self._may_close():
            self.close()

    def unsaved(self) -> bool:
        return bool(self.advanced.unsaved_games()) or self._patch() != self._on_file

    def _may_close(self) -> bool:
        """Whether nothing is lost, or the user says that it may be."""
        if not self.unsaved():
            return True
        choice = self._ask_unsaved(self.advanced.unfinished())
        if choice == "save":
            return self.save()
        self.discarded = choice == "discard"
        return self.discarded

    def _ask_unsaved(self, unfinished: int) -> str:
        """"save", "discard" or "" to stay."""
        box = QtWidgets.QMessageBox(self)
        box.setIcon(QtWidgets.QMessageBox.Icon.Question)
        box.setWindowTitle("gamehail settings")
        box.setText("Save your changes?")
        if unfinished:
            box.setInformativeText(
                f"{unfinished} row{'s' * (unfinished != 1)} in the word lists on the Advanced "
                "tab cannot be saved: one side is empty, or the word is there twice.")
        roles = QtWidgets.QMessageBox.ButtonRole
        save = box.addButton("Save", roles.AcceptRole)
        discard = box.addButton("Discard", roles.DestructiveRole)
        stay = box.addButton("Keep editing", roles.RejectRole)
        box.setDefaultButton(save)
        box.setEscapeButton(stay)
        box.exec()
        clicked = box.clickedButton()
        box.deleteLater()
        return "save" if clicked is save else "discard" if clicked is discard else ""

    @staticmethod
    def _page() -> tuple[QtWidgets.QWidget, QtWidgets.QVBoxLayout]:
        page = QtWidgets.QWidget()
        layout = QtWidgets.QVBoxLayout(page)
        layout.setContentsMargins(0, theme.S, theme.XS, 0)
        layout.setSpacing(theme.M)
        return page, layout

    def _configured_backend(self) -> BackendConfig:
        if self.cfg.path and self.cfg.path.is_file():
            try:
                return cfgmod.load(self.cfg.path, self.cfg.profile).backend
            except (OSError, ValueError, TypeError) as exc:
                log.warning("could not re-read %s: %s", self.cfg.path, exc)
        return cfgmod.replace(self.cfg.backend)

    @staticmethod
    def _scrolled(page: QtWidgets.QWidget) -> QtWidgets.QScrollArea:
        area = QtWidgets.QScrollArea()
        area.setWidgetResizable(True)
        area.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)
        area.setWidget(page)
        # The tab's own background, not the darker one of a scrolled view.
        area.viewport().setAutoFillBackground(False)
        page.setAutoFillBackground(False)
        # Scroll down when the window is short, never sideways.
        area.setMinimumWidth(page.minimumSizeHint().width()
                             + area.verticalScrollBar().sizeHint().width())
        return area

    # -- audio -------------------------------------------------------------
    def _audio_tab(self) -> QtWidgets.QWidget:
        page, layout = self._page()
        self._installed = voicelib.installed()
        layout.addWidget(self._mic_box())
        layout.addWidget(self._channel_box())
        layout.addWidget(self._route_box())
        layout.addWidget(self._voice_box())
        layout.addStretch(1)
        self._explain_default_voice()
        return page

    def _mic_box(self) -> QtWidgets.QGroupBox:
        box = QtWidgets.QGroupBox("Microphone")
        layout = QtWidgets.QVBoxLayout(box)
        self.mic = shrinkable(QtWidgets.QComboBox())
        self.mic.addItem("System default", "")
        select(self.mic, self.cfg.stt.input_device)  # the others come with `_list_mics`
        self.mic.setAccessibleName("Microphone")
        self.mic_test = QtWidgets.QPushButton("Test")
        self.mic_test.setToolTip("Records for 3 seconds, then shows the level and what "
                                 "was understood.")
        self.mic_test.clicked.connect(self._test_mic)
        layout.addLayout(row_of(self.mic, self.mic_test))
        self.mic_result = QtWidgets.QLabel("")
        self.mic_result.setWordWrap(True)
        self.mic_result.hide()
        layout.addWidget(self.mic_result)
        self._recording = QtCore.QTimer(self, singleShot=True)
        self._recording.timeout.connect(lambda: say(self.mic_result, "Transcribing…"))
        return box

    def _list_mics(self, devices: list[InputDevice]) -> None:
        chosen = self.mic.currentData()
        self.mic.clear()
        self.mic.addItem("System default", "")
        for device in devices:
            self.mic.addItem(device.name, device.id)
        select(self.mic, chosen, "{} (not connected)")

    def _channel_box(self) -> QtWidgets.QGroupBox:
        box = QtWidgets.QGroupBox("Where answers are spoken")
        layout = QtWidgets.QVBoxLayout(box)
        grid = QtWidgets.QGridLayout()
        grid.setHorizontalSpacing(theme.S)
        for column, text in enumerate(ChannelRow.HEADERS):
            if text:
                heading = hint(text)
                heading.setWordWrap(False)
                grid.addWidget(heading, 0, column)
        self._sinks = sinks = pipewire_sinks()
        self.channel_rows = [ChannelRow(ch, sinks, self._test_channel,
                                        self._choose_channel_voice, self._installed)
                             for ch in self.cfg.tts.channels]
        for index, row in enumerate(self.channel_rows, start=1):
            row.add_to(grid, index)
            row.enabled.toggled.connect(self._explain_default_voice)
            row.voice.changed.connect(self._explain_default_voice)
        for column, stretch in ((1, 3), (2, 1), (4, 2), (5, 2)):
            grid.setColumnStretch(column, stretch)
        layout.addLayout(grid)
        chat = sinks.get("openwave_chat_mix", "openwave_chat_mix")
        layout.addWidget(hint(f"Everyone on voice chat hears a channel that plays on "
                              f"{chat}."))
        return box

    def _route_box(self) -> QtWidgets.QGroupBox:
        box = QtWidgets.QGroupBox("Which channels each way of asking uses")
        layout = QtWidgets.QVBoxLayout(box)
        grid = QtWidgets.QGridLayout()
        grid.setHorizontalSpacing(theme.XL)
        grid.setVerticalSpacing(theme.XS // 2)
        self.route_boxes: dict[str, dict[str, QtWidgets.QCheckBox]] = {}
        self._route_keys: list[QtWidgets.QLabel] = []
        channels = self.cfg.tts.channels
        for column, ch in enumerate(channels, start=1):
            grid.addWidget(hint(ch.name), 0, column,
                           QtCore.Qt.AlignmentFlag.AlignHCenter)
        for row, (action, name) in enumerate(ACTIONS.items(), start=1):
            grid.addWidget(QtWidgets.QLabel(name), row, 0)
            self.route_boxes[action] = {}
            current = self.cfg.tts.routes.get(action, [])
            for column, ch in enumerate(channels, start=1):
                tick = QtWidgets.QCheckBox()
                tick.setChecked(ch.name in current)
                tick.setAccessibleName(f"{name}: speak on {ch.name}")
                grid.addWidget(tick, row, column, QtCore.Qt.AlignmentFlag.AlignHCenter)
                self.route_boxes[action][ch.name] = tick
            key = hint(key_label(getattr(self.cfg.hotkeys, action)))
            key.setVisible(self.cfg.hotkeys.enabled)
            grid.addWidget(key, row, len(channels) + 1)
            self._route_keys.append(key)
        grid.setColumnStretch(len(channels) + 2, 1)
        layout.addLayout(grid)
        return box

    def _voice_box(self) -> QtWidgets.QGroupBox:
        box = QtWidgets.QGroupBox("Speech")
        form = Form(box)

        self.tts_enabled = QtWidgets.QCheckBox("Speak answers")
        self.tts_enabled.setChecked(self.cfg.tts.enabled)
        form.add("", self.tts_enabled)

        self.voice = VoiceButton()
        self.voice.clicked.connect(self._choose_default_voice)
        self._fill_default_voice(str(self.cfg.tts.voice_model or ""))
        self.preview_voice = QtWidgets.QPushButton("Preview")
        self.preview_voice.setToolTip("Plays a sample on your own output, never the "
                                      "squad's.")
        self.preview_voice.clicked.connect(self._preview_voice)
        get_more = QtWidgets.QPushButton("Get voices…")
        get_more.clicked.connect(self._open_voice_downloader)
        form.add("Default voice", row_of(self.voice, self.preview_voice, get_more))
        self.voice_note = hint()
        form.add("", self.voice_note)

        # The config holds length_scale, where longer is slower; the slider shows speed.
        self._length_scale = self.cfg.tts.length_scale or 1.0
        speed = round(100 / self._length_scale)
        self.speed = QtWidgets.QSlider(QtCore.Qt.Orientation.Horizontal)
        self.speed.setRange(min(60, speed), max(150, speed))
        self.speed.setValue(speed)
        self.speed_label = readout(f"{speed / 100:.2f}×")
        self.speed.valueChanged.connect(self._set_speed)
        form.add("Speaking speed", row_of(self.speed, self.speed_label))

        self.peak, self.peak_label = percent_slider(round(self.cfg.tts.peak * 100), 10, 100)
        self.peak.setToolTip("The loudest a spoken sentence may get, before each "
                             "channel's volume.")
        form.add("Loudness limit", row_of(self.peak, self.peak_label))
        width = self.speed_label.fontMetrics().horizontalAdvance("0.00×") + 4
        for label in (self.speed_label, self.peak_label):
            label.setMinimumWidth(width)
        return box

    def _set_speed(self, percent: int) -> None:
        self._length_scale = round(100 / percent, 2)
        self.speed_label.setText(f"{percent / 100:.2f}×")

    def _fill_default_voice(self, current: str | None = None) -> None:
        if current is None:
            current = self.voice.value
        if not current and self._installed:
            current = str(self._installed[0])
        show_voice(self.voice, self._installed, current, first="No voices installed")

    def _explain_default_voice(self, *_args) -> None:
        """Say so when every channel has its own voice and this one is never heard."""
        used = [row for row in self.channel_rows if row.enabled.isChecked()]
        unused = bool(used) and all(row.voice.value for row in used)
        say(self.voice_note, "Not used right now: every channel above has its own voice."
            if unused else "")

    # Choosing a voice, and hearing one first.
    def _choose_default_voice(self) -> None:
        if not self._installed:
            self._open_voice_downloader()
            return
        chosen = self._pick_voice("Default voice", self.voice.value)
        if chosen is not None:
            self._fill_default_voice(chosen)

    def _choose_channel_voice(self, row: ChannelRow) -> None:
        default = voice_info(self.voice.value).name if self.voice.value else "none"
        chosen = self._pick_voice(f"Voice of {row.channel.name}", row.voice.value,
                                  first=f"Default voice ({default})")
        if chosen is not None:
            row.refresh_voices(self._installed, chosen)

    def _voice_picker(self, title: str, current: str, first: str | None = None) -> VoicePicker:
        output = self._own_output()
        target = output["target"] if output else ""
        name = self._sinks.get(target, target) if target != "default" else ""
        return VoicePicker(self._installed, current, title, self.sampler, self._play_sample,
                           name or "your default output", first, self)

    def _pick_voice(self, title: str, current: str, first: str | None = None) -> str | None:
        picker = self._voice_picker(title, current, first)
        picker.exec()
        picker.deleteLater()
        return picker.chosen

    def _outputs(self) -> tuple:
        """What is on screen now, saved or not, as `own_output` wants it."""
        routes = {action: [name for name, box in boxes.items() if box.isChecked()]
                  for action, boxes in self.route_boxes.items()}
        return ([row.values() for row in self.channel_rows], routes, default_sink(),
                self._sinks, self.cfg.tts.player)

    def _own_output(self) -> dict | None:
        """Where samples play."""
        return own_output(*self._outputs())

    def _preview_voice(self) -> None:
        if self.sampler.key is not None:
            self.sampler.stop()
        elif self.voice.value:
            self._play_sample(self.voice.value)
        else:
            self.status.setText("No voice installed. Use Get voices…")

    def _play_sample(self, value: str) -> None:
        """Let a voice introduce itself; an empty value is the default voice."""
        output = self._own_output()
        voice = value or self.voice.value
        if output is None:
            self.sampler.fail("every output here can be heard by the squad")
        elif not voice:
            self.sampler.fail("no voice is installed")
        else:
            self._speak(value, output, voice, [
                f"This is {voice_info(voice).name}.",
                "Shields are holding, and the next station is two minutes away."])

    def _speak(self, key: str, output: dict, voice: str, sentences: list[str],
               diverted: str = "") -> None:
        self._diverted = diverted
        self.sampler.play(key, sentences, target=output["target"],
                          app_name=output["app_name"], volume=output["volume"], voice=voice,
                          length_scale=self._length_scale,
                          peak=round(self.peak.value() / 100, 2))

    def _show_sampling(self) -> None:
        playing = self.sampler.key
        self.preview_voice.setText("Preview" if playing is None else "Stop")
        if self.sampler.error:
            self.status.setText(f"Cannot speak: {self.sampler.error}.")
        elif playing is not None:
            self.status.setText(
                f"Playing on your own output: voice chat hears {self._diverted}. To test it "
                f"for real, run gamehail say --channel {self._diverted} test."
                if self._diverted else "Playing a test phrase…")
        elif self.status.text().startswith(("Playing", "Cannot speak")):
            self.status.setText("")

    def _open_voice_downloader(self) -> None:
        dialog = VoiceDownloader(self, self.cfg.tts.kokoro_model)
        dialog.exec()
        dialog.deleteLater()
        self._installed = voicelib.installed()
        self._fill_default_voice()
        for row in self.channel_rows:
            row.refresh_voices(self._installed)
        if dialog.fetched:
            self._jobs.call(self.engine.voices_changed)

    # -- assistant ---------------------------------------------------------
    def _assistant_tab(self) -> QtWidgets.QWidget:
        page, layout = self._page()

        game_box = QtWidgets.QGroupBox("Game")
        form = Form(game_box)
        self.game = shrinkable(QtWidgets.QComboBox())
        self.game.addItem("Follow the game that is running", "")
        for module in sorted(self._modules.values(), key=lambda m: m.name.lower()):
            self.game.addItem("", module.id)
        self._name_games()
        select(self.game, self.cfg.games.override, "{} (not installed)")
        form.add("Answer for", self.game)
        form.add("", hint("Each game brings its own data sources, instructions and "
                             "vocabulary."))
        layout.addWidget(game_box)

        claude_box = QtWidgets.QGroupBox("Claude")
        form = Form(claude_box)
        self.model = shrinkable(QtWidgets.QComboBox())
        self.model.setEditable(True)
        self.model.addItems(["sonnet", "opus", "haiku"])
        self.model.setCurrentText(self._backend.model)
        form.add("Model", self.model)
        self.effort = shrinkable(QtWidgets.QComboBox())
        for name in ("low", "medium", "high"):
            self.effort.addItem(name.capitalize(), name)
        select(self.effort, self._backend.effort or "low")
        self.effort.setToolTip("How long it may think. Low answers soonest.")
        form.add("Effort", self.effort)
        self.module_note = hint()
        form.add("", self.module_note)
        self.mode = shrinkable(QtWidgets.QComboBox())
        for name, text in MODES.items():
            self.mode.addItem(text, name)
        select(self.mode, self.cfg.backend.mode)
        form.add("Session", self.mode)
        layout.addWidget(claude_box)
        self.game.currentIndexChanged.connect(self._explain_module)
        self._explain_module()

        input_box = QtWidgets.QGroupBox("Asking")
        inputs = QtWidgets.QVBoxLayout(input_box)
        self.screen_enabled = QtWidgets.QCheckBox(
            "Send a picture of the game with \"Ask with a screenshot\"")
        self.screen_enabled.setChecked(self.cfg.screen.enabled)
        inputs.addWidget(self.screen_enabled)
        self.hotkeys_enabled = QtWidgets.QCheckBox(
            "Listen for keyboard and joystick hotkeys")
        self.hotkeys_enabled.setChecked(self.cfg.hotkeys.enabled)
        self.hotkeys_enabled.setToolTip(
            "Reads /dev/input directly, which needs membership of the `input` group.")
        self.hotkeys_enabled.toggled.connect(self._explain_hotkeys)
        inputs.addWidget(self.hotkeys_enabled)
        self.hotkey_note = hint(" ")
        inputs.addWidget(self.hotkey_note)
        self._explain_hotkeys(self.cfg.hotkeys.enabled)
        layout.addWidget(input_box)
        layout.addStretch(1)
        return page

    def _name_games(self) -> None:
        for index in range(1, self.game.count()):
            module = self._modules.get(self.game.itemData(index))
            if module is not None:
                running = self._detected and module.id == self._detected.id
                name = "No game (general questions)" if module.id == "generic" else module.name
                self.game.setItemText(index, f"{name} (running)" if running else name)

    def _detect(self) -> None:
        """A game may have started since the window was last open."""
        self._detected = gamemodules.detect(self._modules)
        self._name_games()
        self._explain_module()
        self._show_game()

    def _show_game(self, *_args) -> None:
        self.advanced.show_game(self._active_module(), follows=not self.game.currentData())

    def _go_to_game(self) -> None:
        self.tabs.setCurrentIndex(1)
        self.game.setFocus()

    def _active_module(self) -> gamemodules.GameModule | None:
        """The module that answers with the game chosen on screen (gamemodules.resolve)."""
        chosen = self._modules.get(self.game.currentData() or "")
        if chosen is None and self.cfg.games.auto_switch:
            chosen = self._detected
        return chosen or self._modules.get(self.cfg.games.default)

    def _explain_module(self, *_args) -> None:
        """A game module's own model and effort win over the ones here: say so."""
        module = self._active_module()
        own = {k: v for k, v in (("model", module.model), ("effort", module.effort))
               if v} if module else {}
        pinned = bool(self.game.currentData())
        # With the game pinned these can never apply; following the running game, they
        # still do for the games that set nothing.
        self.model.setEnabled(not (pinned and "model" in own))
        self.effort.setEnabled(not (pinned and "effort" in own))
        if not own:
            say(self.module_note, "")
            return
        values = ", ".join(f"{k} \"{v}\"" for k, v in own.items())
        path = str(gamemodules.user_dir() / f"{module.id}.toml")
        path = path.replace(str(Path.home()), "~", 1)
        say(self.module_note,
            f"{module.name} uses its own settings: {values}. "
            f"Change them under [game] in {path}."
            + ("" if pinned else " The choices above are for games that set none."))

    def _explain_hotkeys(self, enabled: bool) -> None:
        keys = self.cfg.hotkeys
        for label in self._route_keys:
            label.setVisible(enabled)
        if enabled:
            bound = [f"{name}: {key_label(getattr(keys, action))}"
                     for action, name in ACTIONS.items()]
            bound.append(f"Cancel: {key_label(keys.cancel)}")
            say(self.hotkey_note, ",  ".join(bound) + ". Change them under [hotkeys] in "
                "config.toml; gamehail keys prints the names.")
        else:
            say(self.hotkey_note, "Off: questions come from the Stream Deck or "
                                  "gamehail ctl.")

    # -- overlay -----------------------------------------------------------
    def _overlay_tab(self) -> QtWidgets.QWidget:
        cfg = self.cfg.overlay
        page, layout = self._page()

        self.overlay_enabled = QtWidgets.QCheckBox("Show answers on screen")
        self.overlay_enabled.setChecked(cfg.enabled)
        layout.addWidget(self.overlay_enabled)
        self.overlay_card = QtWidgets.QCheckBox(
            "Show an info card with an answer about one thing")
        self.overlay_card.setChecked(cfg.card)
        self.overlay_card.setToolTip("Prices, stats and where to find it, as the game's data "
                                     "has them.")
        self.overlay_card.setEnabled(cfg.enabled)
        self.overlay_enabled.toggled.connect(self.overlay_card.setEnabled)
        layout.addWidget(self.overlay_card)

        look = QtWidgets.QGroupBox("Look")
        look_layout = QtWidgets.QVBoxLayout(look)
        self.preview = OverlayPreview()
        look_layout.addWidget(self.preview)
        form = Form()
        self.font_size = spin(cfg.font_size, 11, 40, " px")
        form.add("Text size", row_of(self.font_size, stretch=None))
        self.overlay_width = spin(cfg.width, 320, 1600, " px", step=20)
        form.add("Width", row_of(self.overlay_width, stretch=None))
        self.opacity, self.opacity_label = percent_slider(
            round(cfg.opacity * 100), round(theme.MIN_OPACITY * 100), 100)
        self.opacity.setToolTip("Only the background fades; the text stays solid.")
        form.add("Background opacity", row_of(self.opacity, self.opacity_label))
        look_layout.addLayout(form)
        layout.addWidget(look)

        behaviour = QtWidgets.QGroupBox("Timing and position")
        form = Form(behaviour)
        self.hide_after = QtWidgets.QDoubleSpinBox()
        self.hide_after.setRange(0, max(300, cfg.hide_after_s))
        self.hide_after.setDecimals(0 if float(cfg.hide_after_s).is_integer() else 1)
        self.hide_after.setSuffix(" s")
        self.hide_after.setSpecialValueText("Never")
        self.hide_after.setValue(max(0, cfg.hide_after_s))
        form.add("Hide an answer after", row_of(self.hide_after, stretch=None))
        self.corner = QtWidgets.QComboBox()
        for name, text in CORNERS.items():
            self.corner.addItem(text, name)
        select(self.corner, cfg.corner)
        # A Wayland window cannot place itself, so a corner would be a dead control.
        if QtGui.QGuiApplication.platformName().startswith("wayland"):
            self.corner.setParent(self)
            self.corner.hide()
        else:
            form.add("Corner", row_of(self.corner, stretch=None))
        self.card_place = QtWidgets.QComboBox()
        self.card_place.addItem("Under the answer", "under")
        self.card_place.addItem("In its own place", "own")
        select(self.card_place, cfg.card_place)
        self.card_place.setEnabled(cfg.enabled and cfg.card)
        for box in (self.overlay_enabled, self.overlay_card):
            box.toggled.connect(lambda _on: self.card_place.setEnabled(
                self.overlay_enabled.isChecked() and self.overlay_card.isChecked()))
        form.add("Info card", row_of(self.card_place, stretch=None))
        self.move_overlay = QtWidgets.QPushButton("Show and drag into place")
        self.move_overlay.setToolTip("Shows the answer box, and the info card if it has its "
                                     "own place. Save first after changing that.")
        self.move_overlay.clicked.connect(self._move_overlay)
        form.add("Position", row_of(self.move_overlay, stretch=None))
        self.move_note = hint("To move it, open these settings from the tray icon while "
                              "gamehail is running.")
        form.add("", self.move_note)
        layout.addWidget(behaviour)
        layout.addWidget(self._obs_box())
        layout.addStretch(1)

        for signal in (self.font_size.valueChanged, self.overlay_width.valueChanged,
                       self.opacity.valueChanged):
            signal.connect(self._refresh_preview)
        self._refresh_preview()
        return page

    def _obs_box(self) -> QtWidgets.QGroupBox:
        cfg = self.cfg.obs
        box = QtWidgets.QGroupBox("Stream with OBS")
        layout = QtWidgets.QVBoxLayout(box)
        self.obs_enabled = QtWidgets.QCheckBox("Offer the answers and cards as pages for OBS")
        self.obs_enabled.setChecked(cfg.enabled)
        self.obs_squad_only = QtWidgets.QCheckBox("Only answers the squad heard")
        self.obs_squad_only.setChecked(cfg.squad_only)
        self.obs_squad_only.setEnabled(cfg.enabled)
        self.obs_enabled.toggled.connect(self.obs_squad_only.setEnabled)
        self.obs_enabled.toggled.connect(self._show_obs)
        layout.addWidget(self.obs_enabled)
        layout.addWidget(self.obs_squad_only)
        self.obs_note = hint()
        layout.addWidget(self.obs_note)

        grid = QtWidgets.QGridLayout()
        grid.setHorizontalSpacing(theme.L)
        grid.setVerticalSpacing(theme.S)
        for column, text in enumerate(("Shows", "URL", "Width", "Height")):
            heading = hint(text)
            heading.setWordWrap(False)
            grid.addWidget(heading, 0, column)
        self.obs_urls: dict[str, QtWidgets.QLabel] = {}
        self.obs_copy: dict[str, QtWidgets.QPushButton] = {}
        for row, (shows, path, width, height) in enumerate(OBS_PAGES, start=1):
            url = self.obs_urls[path] = QtWidgets.QLabel()
            url.setTextInteractionFlags(QtCore.Qt.TextInteractionFlag.TextSelectableByMouse)
            copy = self.obs_copy[path] = QtWidgets.QPushButton("Copy")
            copy.setAccessibleName(f"Copy the URL of {shows.lower()}")
            copy.setMinimumWidth(copy.fontMetrics().horizontalAdvance("Copied") + 2 * theme.L)
            copy.clicked.connect(lambda _checked, path=path: self._copy_obs(path))
            for column, widget in enumerate((QtWidgets.QLabel(shows), url,
                                             QtWidgets.QLabel(str(width)),
                                             QtWidgets.QLabel(str(height)), copy)):
                grid.addWidget(widget, row, column)
        grid.setColumnStretch(1, 1)
        layout.addLayout(grid)
        layout.addWidget(hint(
            "In OBS, add a Browser source, paste a URL and set its width and height. It stays "
            "empty until you ask something. Answers that may come from your knowledge folder "
            "never appear there."))
        self._show_obs()
        return box

    def _show_obs(self, *_args) -> None:
        """The addresses, and why they do not work if they should."""
        obs = "" if self.engine.in_process else self.engine.status().obs
        base = obs if obs.startswith("http") else f"http://127.0.0.1:{self.cfg.obs.port}"
        for path, url in self.obs_urls.items():
            url.setText(f"{base}/{path}")
        wrong = ""
        if self.obs_enabled.isChecked():
            if obs.startswith("failed: "):
                why = sentence(obs.removeprefix("failed: "))
                wrong = (f"Not working. {why}. Close that program and press Save, or set another "
                         "port under [obs] in config.toml, press Save and copy the URLs again.")
            elif self.engine.in_process and self.engine.connected:  # the Python daemon's own
                wrong = "Not available here: gamehail run has no pages. They need gamehaild."
        theme.tint(self.obs_note, theme.RED if wrong else theme.QUIET)
        say(self.obs_note, wrong)

    def _copy_obs(self, path: str) -> None:
        QtWidgets.QApplication.clipboard().setText(self.obs_urls[path].text())
        button = self.obs_copy[path]
        button.setText("Copied")
        later(button, 1500, lambda: button.setText("Copy"))

    def _overlay_values(self) -> dict:
        return {
            "enabled": self.overlay_enabled.isChecked(),
            "corner": self.corner.currentData(),
            "width": self.overlay_width.value(),
            "font_size": self.font_size.value(),
            "opacity": round(self.opacity.value() / 100, 2),
            "hide_after_s": float(self.hide_after.value()),
            "card": self.overlay_card.isChecked(),
            "card_place": self.card_place.currentData(),
        }

    def _refresh_preview(self, *_args) -> None:
        self.preview.show_config(OverlayConfig(**self._overlay_values()))

    def _move_overlay(self) -> None:
        self._jobs.call(self.engine.move_overlay, failed=self._could_not)

    def _could_not(self, exc: Exception) -> None:
        self.status.setText(f"{sentence(explain(exc))}.")

    # -- actions -----------------------------------------------------------
    def _test_channel(self, values: dict) -> None:
        """Speak a phrase through one channel using the values currently on screen.

        An attached UI keeps it off voice chat: it speaks the squad's voice at the squad's
        volume, but on the user's own output, and says so.
        """
        name, output, diverted = values["name"], values, ""
        voice = values.get("voice_model") or self.voice.value
        if not self.engine.in_process and heard_by_others(name, *self._outputs()):
            own = self._own_output()
            if own is None:
                self.sampler.fail("every output here can be heard by the squad")
                return
            output, diverted = {**own, "volume": values["volume"]}, name
        self._speak(f"channel {name}", output, voice, [f"gamehail on channel {name}."],
                    diverted)

    def _test_mic(self) -> None:
        self.mic_test.setEnabled(False)
        say(self.mic_result, f"Speak now: recording for {MIC_TEST_S:.0f} seconds…")
        device = self.mic.currentData() or ""
        self._jobs.spawn(lambda: self.engine.mic_test(device, MIC_TEST_S),
                         self._show_mic_test, self._show_mic_test)
        self._recording.start(int(MIC_TEST_S * 1000))

    def _show_mic_test(self, result: MicResult | Exception) -> None:
        self._recording.stop()
        self.mic_test.setEnabled(True)
        if isinstance(result, Exception):
            text = f"{sentence(explain(result)).rstrip('.')}."
        elif not result.seconds:
            text = "No audio arrived from this microphone."
        else:
            text = f"Level {result.peak:.0%}. " + (
                f"Transcription failed: {result.failed}" if result.failed
                else f"Heard: {result.text}" if result.text else "No words recognised.")
        say(self.mic_result, text)

    def _patch(self) -> dict:
        """What is on screen, all but the Advanced tab."""
        channels = [row.values() for row in self.channel_rows]
        routes = {
            action: [name for name, box in boxes.items() if box.isChecked()]
            for action, boxes in self.route_boxes.items()
        }
        return {
            "stt": {"input_device": self.mic.currentData() or ""},
            "tts": {
                "enabled": self.tts_enabled.isChecked(),
                "channels": channels,
                "routes": routes,
                "voice_model": self.voice.value,
                "length_scale": self._length_scale,
                "peak": round(self.peak.value() / 100, 2),
            },
            "backend": {
                "mode": self.mode.currentData(),
                "model": self.model.currentText().strip(),
                "effort": self.effort.currentData(),
            },
            "screen": {"enabled": self.screen_enabled.isChecked()},
            "hotkeys": {"enabled": self.hotkeys_enabled.isChecked()},
            "games": {"override": self.game.currentData() or ""},
            "overlay": self._overlay_values(),
            "obs": {"enabled": self.obs_enabled.isChecked(),
                    "squad_only": self.obs_squad_only.isChecked()},
        }

    def save(self) -> bool:
        patch = self._patch()
        advanced = self.advanced.patch()
        self._left_out = self.advanced.unfinished()
        try:
            cfgmod.save_patch({**patch, **({"advanced": advanced} if advanced else {})},
                              self.cfg.path)
        except (OSError, ValueError) as exc:
            self.status.setText(f"Could not save: {exc}")
            return False
        self._on_file = patch
        self.advanced.saved()
        self.status.setText("Saved. Telling the engine…")
        self._jobs.call(self.engine.reload, self._saved, self._saved_only)
        return True

    def _left_out_note(self) -> str:
        """Rows of the word lists that could not be saved."""
        count = self._left_out
        return (f" {count} unfinished row{'s' * (count != 1)} on the Advanced tab "
                f"{'were' if count != 1 else 'was'} left out.") if count else ""

    def _saved(self, reloaded: Reloaded) -> None:
        """The engine has read the files. The overlay window is this process's own: it is
        only created at startup, so `cfg.overlay.enabled` still says whether there is one."""
        stale = [RESTART_KEYS.get(key, key) for key in reloaded.restart]
        overlay = self.overlay_enabled.isChecked() != self.cfg.overlay.enabled
        parts = ["Saved."]
        if self.engine.in_process:
            stale = ["showing the overlay"] * overlay + stale
            overlay = False
        if stale and self.engine.connected:
            parts.append(f"Restart gamehail to change: {', '.join(stale)}.")
        if overlay:
            parts.append("Showing the overlay changes when gamehail ui is restarted.")
        parts += [f"{in_words(warning)}." for warning in reloaded.warnings]
        self.status.setText(" ".join(parts) + self._left_out_note())
        self._jobs.call(self.engine.refresh, self._show_obs)

    def _saved_only(self, exc: Exception) -> None:
        self.status.setText((
            f"Saved. {sentence(explain(exc))}; it reads this when it starts."
            if isinstance(exc, EngineOffline) else
            f"Saved, but not applied: {explain(exc)}.") + self._left_out_note())


class VoiceDownloader(theme.SpaceWindow, QtWidgets.QDialog):
    """Fetch the Kokoro voices, or one of piper's published ones.

    piper's catalogue is its own `voices.json`, so the list is what actually exists
    rather than a hardcoded guess. All network work runs on a worker thread; the dialog
    polls for progress so no Qt object is touched off the main thread.
    """

    def __init__(self, parent=None, kokoro_model: str = "int8"):
        super().__init__(parent)
        self.setWindowTitle("Get voices")
        self.resize(520, 300)
        self._kokoro_model = kokoro_model
        self._progress = (0.0, "")
        self._error: str | None = None
        self.fetched = False  # whether anything new was downloaded
        self._worker: threading.Thread | None = None
        self._fetching_kokoro = False
        self._listing: tuple[str, list[str]] | None = None  # set by the listing thread

        from .. import kokoro  # with numpy, so only once this dialog is opened

        kokoro_box = QtWidgets.QGroupBox("Kokoro (recommended)")
        kokoro_layout = QtWidgets.QVBoxLayout(kokoro_box)
        size = "350 MB" if kokoro_model == "full" else "120 MB"
        kokoro_layout.addWidget(hint(
            f"Natural-sounding English. One {size} download holds all "
            f"{len(kokoro.VOICES)} US and UK voices."))
        self.get_kokoro = QtWidgets.QPushButton()
        self.get_kokoro.clicked.connect(self._download_kokoro)
        kokoro_layout.addLayout(row_of(self.get_kokoro, stretch=None))

        piper_box = QtWidgets.QGroupBox("piper")
        form = Form(piper_box)
        form.addWidget(hint("More languages, simpler sound. One download per voice, "
                            "about 60 MB each."), 0, 0, 1, 2)
        self.language = QtWidgets.QComboBox()
        for code, name in (("en", "English"), ("de", "German"), ("fr", "French"),
                           ("es", "Spanish"), ("it", "Italian"), ("nl", "Dutch"),
                           ("pl", "Polish"), ("pt", "Portuguese"), ("ru", "Russian")):
            self.language.addItem(name, code)
        self.language.currentIndexChanged.connect(self._list_voices)
        form.add("Language", self.language)
        self.voices = shrinkable(QtWidgets.QComboBox())
        self.get = QtWidgets.QPushButton("Download")
        self.get.clicked.connect(self._download)
        form.add("Voice", row_of(self.voices, self.get))

        self.bar = QtWidgets.QProgressBar()
        self.bar.setRange(0, 100)
        self.bar.hide()
        self.label = QtWidgets.QLabel("")
        self.label.setWordWrap(True)
        close = QtWidgets.QPushButton("Close")
        close.clicked.connect(self.accept)

        for button in (self.get_kokoro, self.get, close):
            button.setAutoDefault(False)  # or the filled one would follow the focus
        layout = QtWidgets.QVBoxLayout(self)
        layout.setContentsMargins(theme.L, theme.L, theme.L, theme.L)
        layout.setSpacing(theme.M)
        layout.addWidget(kokoro_box)
        layout.addWidget(piper_box)
        layout.addStretch(1)
        layout.addWidget(self.bar)
        layout.addLayout(row_of(self.label, close))

        self._refresh_kokoro()
        self._timer = QtCore.QTimer(self)
        self._timer.timeout.connect(self._tick)
        self.finished.connect(self._timer.stop)
        self._timer.start(100)
        self._list_voices()

    # -- listing -----------------------------------------------------------
    def _refresh_kokoro(self) -> None:
        from .. import kokoro

        directory = kokoro.model_dir()
        ready = all((directory / name).is_file() for name in
                    (kokoro.MODELS[self._kokoro_model], kokoro.VOICES_FILE)) and all(
            (directory.parent / f"{voice}{kokoro.SUFFIX}").is_file()
            for voice in kokoro.VOICES)
        self.get_kokoro.setText("Installed" if ready else "Download Kokoro voices")
        self.get_kokoro.setEnabled(not ready)

    def _list_voices(self, *_args) -> None:
        """Fetch the catalogue off the UI thread: with no network it takes 15s to fail."""
        language = self.language.currentData()
        self.voices.clear()
        self.voices.addItem("Loading the list…", "")
        self.get.setEnabled(False)

        def run():
            self._listing = (language, voicelib.available(language))

        threading.Thread(target=run, name="voice-list", daemon=True).start()

    def _fill(self, keys: list[str]) -> None:
        installed = {p.stem for p in voicelib.installed()}
        self.voices.clear()
        for key in keys:
            name = voice_label(f"{key}.onnx").removesuffix(" (piper)")
            self.voices.addItem(f"{name} (installed)" if key in installed else name, key)
        if not keys:
            self.voices.addItem("List unavailable: check the network", "")
        self.get.setEnabled(bool(keys) and self._worker is None)

    # -- downloading -------------------------------------------------------
    def _start(self, job, kokoro_job: bool) -> None:
        if self._worker is not None:
            return
        self.get.setEnabled(False)
        self.get_kokoro.setEnabled(False)
        self._error = None
        self._progress = (0.0, "")
        self._fetching_kokoro = kokoro_job

        def run():
            try:
                job()
            except Exception as exc:  # noqa: BLE001 - reported in the dialog
                self._error = str(exc) or type(exc).__name__

        # Kokoro's download reports no fraction, so its bar only shows that it is alive.
        self.bar.setRange(0, 0 if kokoro_job else 100)
        self.bar.show()
        self._worker = threading.Thread(target=run, name="voice-download", daemon=True)
        self._worker.start()

    def _download_kokoro(self) -> None:
        from .. import kokoro

        self._start(lambda: kokoro.download(self._kokoro_model), kokoro_job=True)

    def _download(self) -> None:
        key = self.voices.currentData()
        if key:
            self._start(lambda: voicelib.download(
                key, progress=lambda f, m: setattr(self, "_progress", (f, m))),
                kokoro_job=False)

    def _tick(self) -> None:
        if self._listing is not None:
            (language, keys), self._listing = self._listing, None
            if language == self.language.currentData():
                self._fill(keys)
        if self._worker is None:
            return
        if self._worker.is_alive():
            if self._fetching_kokoro:
                from .. import kokoro

                done = sum(p.stat().st_size for p in kokoro.model_dir().glob("*")
                           if p.is_file())
                self.label.setText(f"Downloading Kokoro: {done / 1e6:.0f} MB so far")
            else:
                self.bar.setValue(int(self._progress[0] * 100))
                self.label.setText("Downloading…")
            return
        self._worker = None
        self.fetched = self.fetched or not self._error
        self.bar.hide()
        self.label.setText(f"Download failed: {self._error}" if self._error
                           else "Done. Pick the voice in the Audio tab.")
        self._refresh_kokoro()
        self._list_voices()
