"""The overlay's size and what it says in each state.

The box used to be sized one text behind (a layout answers for the text it last laid
out) and at the labels' preferred width instead of the real one, so it was either
clipped or mostly empty. These tests check the size right after each event, with no
event-loop pass in between, because that is when the window is shown.
"""

from __future__ import annotations

import json
import os

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtGui, QtWidgets  # noqa: E402

from gamehail import overlay as overlay_mod  # noqa: E402
from gamehail.config import OverlayConfig  # noqa: E402
from gamehail.overlay import Overlay  # noqa: E402

ANSWER = ("The cheapest listing is Guns Checkmate at Checkmate Station in Pyro, but its "
          "7,029 aUEC price dates from September.")


@pytest.fixture
def overlay():
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    box = Overlay(OverlayConfig())
    yield box
    box.hide()
    box.deleteLater()
    app.processEvents()


def ask(overlay, question="where is the shop"):
    overlay.handle("status", "listening")
    overlay.handle("status", "transcribing")
    overlay.handle("status", f"» {question}")
    overlay.handle("answer", "")


def assert_hugs(overlay):
    """The body has exactly the height its text needs, and only padding follows it."""
    panel, body = overlay.panel, overlay.body
    assert overlay.width() == overlay.cfg.width
    assert overlay.size() == panel.size()
    assert body.height() == body.heightForWidth(body.width())
    assert overlay.height() == body.geometry().bottom() + 1 + panel.PAD_Y
    if overlay.status.isVisibleTo(panel):
        assert body.y() == overlay.status.geometry().bottom() + 1 + panel.GAP
    else:
        assert body.y() == panel.PAD_Y


def test_the_box_hugs_its_text_from_the_first_show(overlay):
    overlay.show_answer(ANSWER)
    assert_hugs(overlay)
    assert overlay.height() < 6 * overlay.body.fontMetrics().height()


def test_it_grows_while_streaming_and_shrinks_for_the_next_answer(overlay):
    ask(overlay)
    heights = []
    for word in (ANSWER + " " + ANSWER).split(" "):
        overlay.handle("append", word + " ")
        assert_hugs(overlay)
        heights.append(overlay.height())
    assert heights == sorted(heights) and heights[-1] > heights[0]

    ask(overlay)
    overlay.handle("answer", "Yes.")
    assert_hugs(overlay)
    assert overlay.height() == heights[0]
    overlay.handle("status", "listening")
    assert overlay.height() < heights[0]


def test_an_endless_answer_stops_short_of_the_screen(overlay):
    overlay.show_answer("word " * 3000)
    screen = QtGui.QGuiApplication.primaryScreen().availableGeometry()
    assert overlay.height() <= screen.height() * 2 // 3
    assert overlay.body.text().endswith("…")
    assert overlay.body.heightForWidth(overlay.body.width()) <= overlay.body.height()


def test_the_question_as_heard_heads_the_answer(overlay):
    ask(overlay, "sell lara night")
    assert overlay.status.text() == "sell lara night"
    assert overlay.panel.state == "thinking"
    overlay.handle("append", "Area18.")
    assert overlay.status.text() == "sell lara night"
    assert overlay.panel.state == "answer"
    overlay.handle("answer", "Area18.")
    assert overlay.status.text() == "sell lara night"


def test_a_long_question_is_cut_while_answering_but_whole_when_pinned(overlay):
    question = " ".join(f"word{i}" for i in range(40))
    ask(overlay, question)
    overlay.handle("answer", "Yes.")
    line = overlay.status.fontMetrics().lineSpacing()
    assert overlay.status.text().endswith("…")
    assert overlay.status.height() <= 2 * line + 1
    overlay.handle("show_last", json.dumps({"question": question, "answer": "Yes."}))
    assert overlay.status.text() == question
    assert_hugs(overlay)


@pytest.mark.parametrize("size", range(11, 41))
def test_a_long_question_gets_all_its_lines_at_every_text_size(overlay, size):
    # At about half the sizes a label needs a pixel per line more than its font metrics.
    overlay.cfg.font_size = size
    question = " ".join(f"word{i}" for i in range(200))

    def lines():
        return round(overlay.status.height() / overlay.status.fontMetrics().lineSpacing())

    ask(overlay, question)
    assert lines() == 2
    assert overlay.status.heightForWidth(overlay.status.width()) == overlay.status.height()
    overlay.handle("show_last", json.dumps({"question": question, "answer": "Yes."}))
    assert lines() == 6
    assert_hugs(overlay)


def test_a_preset_does_not_borrow_the_question_before_it(overlay):
    ask(overlay, "cancelled question")
    overlay.handle("hide", "")
    overlay.handle("answer", "")
    overlay.handle("append", "Yes.")
    assert overlay.status.text() == ""
    assert_hugs(overlay)


@pytest.mark.parametrize("text, title, body", [
    ("heard nothing", "Heard nothing", ""),
    ("heard nothing (mic level 0.00 — wrong input device?)", "Heard nothing",
     "Mic level 0.00 — wrong input device?"),
    ("transcription failed: CUDA out of memory", "Transcription failed",
     "CUDA out of memory"),
])
def test_no_answer_at_all_is_shown_as_a_problem(overlay, text, title, body):
    overlay.handle("status", "transcribing")
    overlay.handle("answer", text)
    assert overlay.panel.state == "error"
    assert (overlay.status.text(), overlay.body.text()) == (title, body)
    assert overlay._hide_timer.isActive()


@pytest.mark.parametrize("text, body", [
    ("[backend timeout]", "Backend timeout"),
    ("[backend error] no credit", "Backend error: no credit"),
    ("no answer", "No answer came back."),
])
def test_a_backend_failure_keeps_the_question(overlay, text, body):
    ask(overlay, "eta")
    overlay.handle("answer", text)
    assert overlay.panel.state == "error"
    assert (overlay.status.text(), overlay.body.text()) == ("eta", body)


def test_an_answer_going_to_the_squad_says_so_until_the_next_question(overlay):
    overlay.handle("status", "listening (answer goes to the squad)")
    assert overlay.status.text() == "Listening"
    for kind, payload in (("status", "transcribing"), ("status", "» eta"), ("answer", ""),
                          ("append", "Two minutes."), ("answer", "Two minutes.")):
        overlay.handle(kind, payload)
        assert overlay.panel.tag.text() == "to squad"
    overlay.handle("status", "listening")
    assert overlay.panel.tag.text() == ""


def test_a_slow_answer_is_not_hidden_while_waiting(overlay):
    ask(overlay)
    assert overlay._hide_timer.interval() > 120_000  # the backend's own timeout
    overlay.handle("append", "Yes")
    assert overlay._hide_timer.interval() > 120_000
    overlay.handle("answer", "Yes")
    assert overlay._hide_timer.interval() == overlay.cfg.hide_after_s * 1000


def test_answers_are_never_parsed_as_markup(overlay):
    overlay.show_answer("<b>5</b> < 6")
    assert overlay.body.text() == "<b>5</b> < 6"
    plain = overlay.body.sizeHint().width()
    overlay.show_answer("5 < 6")
    assert plain > overlay.body.sizeHint().width()


def test_only_the_background_is_see_through(overlay):
    assert overlay.windowOpacity() == 1.0


def test_new_settings_apply_to_the_open_overlay(overlay):
    overlay.show_answer(ANSWER)
    before = overlay.height()
    overlay.cfg.width, overlay.cfg.font_size = 400, 24
    overlay.handle("overlay_config", "")
    assert overlay.width() == 400 and overlay.height() > before
    assert_hugs(overlay)


def test_dragging_survives_settings_unless_the_corner_changed(overlay):
    overlay._user_moved = True
    overlay.handle("append", "text")
    overlay.handle("overlay_config", "")
    assert overlay._user_moved
    overlay.handle("overlay_config", "corner")
    assert not overlay._user_moved


# -- asking again while the previous answer is still streaming ------------------------


def interrupt(overlay):
    """Key down in the middle of an answer; returns what the overlay says then."""
    ask(overlay, "eta")
    overlay.handle("append", ANSWER[:40])
    overlay.handle("status", "listening (answer goes to the squad)")
    return shown(overlay)


def shown(overlay):
    panel = overlay.panel
    return panel.state, overlay.status.text(), overlay.body.text(), panel.tag.text()


LISTENING = ("listening", "Listening", "", "to squad")


def test_the_old_answer_does_not_paint_over_listening(overlay):
    held = True
    overlay._key_held = lambda: held
    assert interrupt(overlay) == LISTENING
    overlay.handle("append", ANSWER[40:])
    assert shown(overlay) == LISTENING
    overlay.handle("answer", ANSWER)
    for _ in range(5):
        overlay._check_key()
    assert shown(overlay) == LISTENING and not overlay._hide_timer.isActive()

    overlay.handle("status", "transcribing")
    assert not overlay._key_timer.isActive()
    overlay.handle("status", "» and back")
    overlay.handle("answer", "")
    assert shown(overlay) == ("thinking", "and back", "Thinking…", "to squad")
    overlay.handle("answer", "Yes.")
    assert shown(overlay) == ("answer", "and back", "Yes.", "to squad")


def test_a_dropped_question_gives_the_box_back_to_the_running_answer(overlay):
    interrupt(overlay)  # and the key goes up: busy, so no event follows
    assert overlay._key_timer.isActive()
    overlay.handle("append", ANSWER[40:80])
    overlay._check_key()
    assert shown(overlay) == LISTENING  # "transcribing" may still be on its way
    overlay._check_key()
    assert shown(overlay) == ("answer", "eta", ANSWER[:80], "")
    assert not overlay._key_timer.isActive()
    overlay.handle("append", ANSWER[80:])
    overlay.handle("answer", ANSWER)
    assert shown(overlay) == ("answer", "eta", ANSWER, "")
    assert overlay._hide_timer.interval() == overlay.cfg.hide_after_s * 1000


def test_a_dropped_question_shows_an_answer_that_finished_meanwhile(overlay):
    interrupt(overlay)
    overlay.handle("answer", ANSWER)
    overlay._check_key()
    overlay._check_key()
    assert shown(overlay) == ("answer", "eta", ANSWER, "")
    assert overlay._hide_timer.isActive()


def test_a_tap_or_cancel_lets_the_running_answer_carry_on(overlay):
    interrupt(overlay)
    overlay.handle("hide", "")
    assert not overlay.isVisible() and not overlay._key_timer.isActive()
    overlay.handle("append", ANSWER[40:])
    assert shown(overlay) == ("answer", "eta", ANSWER, "")


def test_a_preset_finishing_under_a_new_question_is_not_a_problem(overlay):
    """Presets do not wait their turn, so one can end while speech is transcribed."""
    overlay.handle("answer", "")
    overlay.handle("append", "Yes. ")
    overlay.handle("status", "listening")
    overlay.handle("status", "transcribing")
    overlay.handle("answer", "Yes.")
    assert shown(overlay) == ("transcribing", "Transcribing", "", "")
    overlay.handle("answer", "heard nothing")
    assert shown(overlay) == ("error", "Heard nothing", "", "")


def test_listening_with_nothing_behind_it_needs_no_timer(overlay):
    overlay.handle("status", "listening")
    assert not overlay._key_timer.isActive()


def test_the_daemon_tells_the_overlay_when_a_key_is_held(monkeypatch):
    from queue import Queue
    from types import SimpleNamespace

    from gamehail.config import Config
    from gamehail.engine_client import LocalEngine
    from gamehail.ui import app as app_mod

    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    made = []

    class Ui:
        def __init__(self, _events, overlay, *_args, parent, **_kwargs):
            made.append(overlay)
            self.parent = lambda: parent

    monkeypatch.setattr(app_mod, "Dispatcher", Ui)
    monkeypatch.setattr(app_mod.signal, "signal", lambda *_: None)
    monkeypatch.setattr(QtWidgets.QApplication, "exec", lambda *_: 0)
    cfg = Config()
    cfg.ui.tray = False
    pipe = SimpleNamespace(cfg=cfg, events=Queue(), _press_at={},
                           recorder=SimpleNamespace(level=0.25))
    monkeypatch.setattr(app_mod.theme, "apply", lambda _app: None)
    app_mod.run_ui(cfg, LocalEngine(pipe))
    assert made[0]._mic_level() == 0.25
    assert not made[0]._key_held()
    pipe._press_at["ask_voice"] = 1.0
    assert made[0]._key_held()
    made[0].deleteLater()
    app.processEvents()


# -- the microphone level while listening ----------------------------------------------


class Mic:
    """A clock and a microphone the test moves by hand; `tick` is the meter's timer."""

    def __init__(self, monkeypatch):
        self.now, self.level, self.held = 1000.0, 0.2, True
        monkeypatch.setattr(overlay_mod.time, "monotonic", lambda: self.now)
        self.overlay = Overlay(OverlayConfig(), key_held=lambda: self.held,
                               mic_level=lambda: self.level)

    def tick(self, seconds=0.05):
        self.now += seconds
        self.overlay._read_level()


@pytest.fixture
def mic(monkeypatch):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    mic = Mic(monkeypatch)
    yield mic
    mic.overlay.hide()
    mic.overlay.deleteLater()
    app.processEvents()


def test_the_bars_follow_the_voice_without_growing_the_box(mic, overlay):
    overlay.handle("status", "listening")
    mic.overlay.handle("status", "listening")
    assert mic.overlay.height() == overlay.height()
    assert 40 <= mic.overlay._meter_timer.interval() <= 50
    bars = mic.overlay.panel.bars
    assert bars.isVisibleTo(mic.overlay.panel) and not any(bars.levels)
    assert mic.overlay.panel.rect().contains(bars.geometry())
    mic.level = 0.02
    mic.tick()
    mic.level = 0.3
    mic.tick()
    quiet, loud = list(bars.levels)[-2:]
    assert 0 < quiet < loud <= 1
    # And without a level to show there is no empty meter either.
    assert not overlay.panel.bars.isVisibleTo(overlay.panel)
    assert not overlay._meter_timer.isActive()


def test_the_bars_give_way_when_the_line_is_full(mic):
    mic.overlay.cfg.width, mic.overlay.cfg.font_size = 320, 24
    mic.overlay.handle("status", "listening (screenshot captured)")
    panel = mic.overlay.panel
    assert not panel.bars.isVisibleTo(panel) or (
        panel.bars.geometry().right() < panel.tag.geometry().left())


def test_a_silent_microphone_is_named_while_the_key_is_held(mic):
    mic.overlay.handle("status", "listening (answer goes to the squad)")
    height = mic.overlay.height()
    mic.level = 0.0
    mic.tick()
    mic.tick(2.4)
    assert shown(mic.overlay) == LISTENING
    mic.tick(0.2)
    assert shown(mic.overlay) == ("silent", "No sound from the mic", "", "to squad")
    assert mic.overlay.height() == height
    mic.level = 0.1
    mic.tick()
    assert shown(mic.overlay) == LISTENING


@pytest.mark.parametrize("level", [0.003, 0.0005])
def test_a_quiet_room_is_not_a_silent_microphone(mic, level):
    mic.overlay.handle("status", "listening")
    mic.level = level
    for _ in range(100):
        mic.tick()
    assert mic.overlay.panel.state == "listening"


def test_a_gated_microphone_is_trusted_once_a_voice_came_through(mic):
    mic.overlay.handle("status", "listening")
    mic.level = 0.2
    mic.tick()
    mic.level = 0.0  # the gate closes while the pilot thinks
    mic.tick(10)
    assert mic.overlay.panel.state == "listening"
    # The next recording has to prove itself again: it may have been muted since.
    mic.overlay.handle("status", "listening")
    mic.tick()
    mic.tick(2.6)
    assert mic.overlay.panel.state == "silent"


def test_a_click_does_not_prove_a_muted_microphone(mic):
    mic.overlay.handle("status", "listening")
    mic.level = 0.002
    mic.tick()
    mic.level = 0.0
    mic.tick(2.6)
    assert mic.overlay.panel.state == "silent"


def test_a_microphone_gets_time_to_open(mic):
    mic.overlay.handle("status", "listening")
    mic.level = None
    mic.tick(2.0)
    assert mic.overlay.panel.state == "listening"
    mic.level = 0.0  # open now: the silence is counted from here
    mic.tick(0.1)
    mic.tick(2.4)
    assert mic.overlay.panel.state == "listening"
    mic.tick(0.2)
    assert mic.overlay.panel.state == "silent"


def test_a_microphone_that_never_opens_is_named_too(mic):
    mic.overlay.handle("status", "listening")
    mic.level = None
    mic.tick(2.6)
    assert mic.overlay.panel.state == "silent"


@pytest.mark.parametrize("kind, payload", [
    ("status", "transcribing"), ("hide", ""), ("answer", ""), ("show_last", ""),
    ("move_overlay", "")])
def test_the_meter_runs_only_while_listening(mic, kind, payload):
    mic.overlay.handle("status", "listening")
    assert mic.overlay._meter_timer.isActive()
    mic.overlay.handle(kind, payload)
    assert not mic.overlay._meter_timer.isActive()


def test_the_meter_stops_when_a_recording_ends_without_an_event(mic):
    mic.overlay.handle("status", "listening")
    mic.tick()
    mic.level, mic.held = None, False
    mic.tick()
    assert not mic.overlay._meter_timer.isActive()


# -- the seconds counter while thinking ------------------------------------------------


def waited(overlay):
    label = overlay.panel.readout
    return label.text() if label.isVisibleTo(overlay.panel) else ""


def test_a_slow_answer_counts_the_seconds(mic):
    ask(mic.overlay)
    height = mic.overlay.height()
    assert waited(mic.overlay) == "" and mic.overlay._wait_timer.interval() == 2000
    for step, text in ((1.9, ""), (0.2, "2 s"), (1.0, "3 s"), (57.0, "1:00"), (5.0, "1:05")):
        mic.now += step
        mic.overlay._count()
        assert waited(mic.overlay) == text
        assert mic.overlay._wait_timer.isActive()
        assert mic.overlay._wait_timer.interval() <= 1000
    assert mic.overlay.body.text() == "Thinking…"
    assert mic.overlay.height() == height
    assert mic.overlay.panel.rect().contains(mic.overlay.panel.readout.geometry())

    mic.overlay.handle("append", "Yes")
    assert waited(mic.overlay) == "" and not mic.overlay._wait_timer.isActive()
    mic.overlay.handle("answer", "Yes")
    assert not mic.overlay._wait_timer.isActive()


def test_the_count_starts_at_the_question_and_survives_an_interruption(mic):
    mic.overlay.handle("status", "» eta")
    mic.now += 3
    mic.overlay.handle("answer", "")  # the backend got it only now
    assert waited(mic.overlay) == "3 s"
    mic.overlay.handle("status", "listening")
    assert waited(mic.overlay) == "" and not mic.overlay._wait_timer.isActive()
    mic.held = False
    mic.now += 2
    mic.overlay._check_key()
    mic.overlay._check_key()
    assert waited(mic.overlay) == "5 s"
    mic.overlay.handle("answer", "")  # a preset is a question of its own
    assert waited(mic.overlay) == ""


def test_nothing_ticks_while_an_answer_is_up_or_the_box_is_gone(mic):
    def ticking():
        return [t for t in (mic.overlay._meter_timer, mic.overlay._wait_timer,
                            mic.overlay._key_timer) if t.isActive()]

    ask(mic.overlay)
    mic.overlay.handle("answer", "Yes.")
    assert not ticking()
    mic.overlay.handle("show_last", json.dumps({"question": "eta", "answer": "Yes."}))
    assert not ticking()
    ask(mic.overlay)
    mic.overlay.hide()
    assert not ticking()


def test_every_state_has_its_own_glyph(overlay):
    from gamehail.ui import theme

    pictures = {}
    for state in theme.STATES:
        image = QtGui.QImage(32, 32, QtGui.QImage.Format.Format_ARGB32)
        image.fill(0)
        painter = QtGui.QPainter(image)
        overlay_mod.draw_glyph(painter, state, QtCore.QRectF(0, 0, 32, 32), "#ffffff")
        painter.end()
        pictures[state] = bytes(image.constBits().asarray(image.sizeInBytes()))
    assert len(set(pictures.values())) == len(pictures)


def test_the_screenshot_note_does_not_restart_the_meter(overlay):
    """It lands mid-recording: the bars must not drop and a dead mic must stay named."""
    box = overlay
    box._mic_level = lambda: 0.2
    box.handle("status", "listening")
    box._read_level()
    heard = box._heard_at
    box.handle("status", "listening (screenshot captured)")
    assert box._mic_open and box._heard_at == heard and box._meter_timer.isActive()
    box.handle("status", "listening")       # a new press does start over
    assert not box._mic_open


def click(overlay, button):
    where = QtCore.QPointF(5, 5)
    overlay.mousePressEvent(QtGui.QMouseEvent(
        QtCore.QEvent.Type.MouseButtonPress, where, where, button, button,
        QtCore.Qt.KeyboardModifier.NoModifier))


def test_asking_for_the_move_box_again_closes_it(overlay):
    overlay.handle("move_overlay", "")
    assert overlay.isVisible()
    overlay.handle("move_overlay", "")
    assert not overlay.isVisible()
    overlay.handle("move_overlay", "")
    assert overlay.isVisible()


def test_right_click_hides_it_and_says_so(overlay):
    gone = []
    overlay.dismissed.connect(lambda: gone.append(True))
    overlay.handle("move_overlay", "")
    click(overlay, QtCore.Qt.MouseButton.RightButton)
    assert not overlay.isVisible() and gone == [True]


def test_an_answer_right_clicked_away_stays_away_until_the_next_question(overlay):
    overlay.handle("status", "» where")
    overlay.handle("answer", "")
    overlay.handle("append", "The cheapest ")
    click(overlay, QtCore.Qt.MouseButton.RightButton)
    overlay.handle("append", "listing is")
    overlay.handle("answer", "The cheapest listing is")
    assert not overlay.isVisible()
    overlay.handle("status", "listening")
    assert overlay.isVisible()


def test_the_move_box_goes_soon_after_it_is_dropped(overlay):
    overlay.handle("move_overlay", "")
    overlay._dragged = True     # what a drag the compositor accepted leaves behind
    where = QtCore.QPointF(5, 5)
    overlay.enterEvent(QtGui.QEnterEvent(where, where, where))
    assert overlay._hide_timer.remainingTime() < 2 * overlay_mod.DROPPED_MS  # not the 45 s
