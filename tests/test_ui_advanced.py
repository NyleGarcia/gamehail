"""The Advanced tab: what it saves, what it keeps, the word lists and trying a question."""

from __future__ import annotations

import os
import time
import tomllib
from types import SimpleNamespace

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtGui, QtWidgets  # noqa: E402
from PyQt6.QtTest import QTest  # noqa: E402

from fake_engine import FakeEngine  # noqa: E402
from gamehail import config, engine_client, gamemodules, notes, tts  # noqa: E402
from gamehail.engine_client import EngineError, NoEngine, SocketEngine  # noqa: E402
from gamehail.ui import advancedtab  # noqa: E402
from gamehail.ui import settings as settings_mod  # noqa: E402
from gamehail.ui.advancedtab import Draft, look_into, lookup_words  # noqa: E402
from gamehail.ui.settings import SettingsWindow  # noqa: E402

GAME = "star-citizen"
CONFIG = """
[games]
override = "star-citizen"
[advanced.minecraft]
instructions = "I build in creative."
"""
LOCAL = """
[lab]
width = 900
[advanced.star-citizen]
instructions = "I fly a Prospector."
mishears = { "Halsey" = "Hull C", "Knicks" = "Nyx" }
later_version = "kept"
[advanced.elden-ring]
pronounce = { "Radahn" = "Rah Dahn" }
"""
Key = QtCore.Qt.Key


def pump(condition=lambda: False, seconds=5.0, must=True):
    deadline = time.monotonic() + seconds
    while not condition():
        if time.monotonic() > deadline:
            assert not must, "timed out"
            return
        QtWidgets.QApplication.processEvents()
        time.sleep(0.005)


@pytest.fixture
def rig(monkeypatch, tmp_path):
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "data"))
    monkeypatch.setattr(engine_client, "BACKOFF_S", (0.02, 0.05))
    monkeypatch.setattr(settings_mod, "pipewire_sinks", lambda: {})
    monkeypatch.setattr(settings_mod, "default_sink", lambda: "")
    monkeypatch.setattr("gamehail.capture.audio.input_devices", lambda: [])
    monkeypatch.setattr(gamemodules, "detect", lambda *a, **k: None)
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path / "work"}"\n' + CONFIG)
    config.local_path_for(path).write_text(LOCAL)
    made = []

    def window(engine=None):
        cfg = config.load(path)
        made.append(SettingsWindow(cfg, engine or NoEngine(cfg)))
        return made[-1]

    yield SimpleNamespace(window=window, path=path, tmp=tmp_path,
                          file=lambda: tomllib.loads(config.local_path_for(path).read_text()))
    for each in made:
        each.hide()
        each.deleteLater()
    app.processEvents()


@pytest.fixture
def attached(rig):
    fake = FakeEngine(rig.tmp / "engine.sock", config=str(rig.path)).start()
    engine = SocketEngine(fake.path, timeout=1.0)
    engine.start()
    pump(lambda: engine.connected)
    window = rig.window(engine)
    yield window, window.advanced, fake
    window.advanced.stop_trying()
    fake.try_answers.set()
    pump(lambda: not window.advanced._trying)
    window.hide()
    engine.close()
    fake.stop()
    assert not fake.complaints


def switch(window, game):
    window.game.setCurrentIndex(window.game.findData(game))


def on_screen(window):
    window.tabs.setCurrentIndex(2)
    window.show()
    window.activateWindow()
    pump(window.isActiveWindow)


def rows(table):
    return [row.pair() for row in table.rows]


def tried(fake):
    return [m for m in fake.seen if m["cmd"] == "try" and not m.get("stop")]


# -- saving ----------------------------------------------------------------------------


def test_an_untouched_tab_writes_nothing(rig):
    window = rig.window()
    before = rig.file()["advanced"]
    for game in ("minecraft", "elden-ring", "", GAME):  # looking is not touching
        switch(window, game)
    assert not window.unsaved()
    window.save()
    assert rig.file()["advanced"] == before


def test_only_what_was_changed_is_written(rig):
    window = rig.window()
    tab = window.advanced
    assert tab.instructions.toPlainText() == "I fly a Prospector."
    tab.pronounce.rows[0].left.setText("Hull C")
    QTest.keyClicks(tab.pronounce.rows[0].right, "Hull See")
    assert tab.patch() == {GAME: {"pronounce": {"Hull C": "Hull See"}}}
    window.save()
    out = rig.file()
    assert out["advanced"][GAME] == {
        "instructions": "I fly a Prospector.", "later_version": "kept",
        "mishears": {"Halsey": "Hull C", "Knicks": "Nyx"}, "pronounce": {"Hull C": "Hull See"}}
    assert out["advanced"]["elden-ring"] == {"pronounce": {"Radahn": "Rah Dahn"}}
    assert "minecraft" not in out["advanced"]
    assert out["lab"] == {"width": 900}
    assert not window.unsaved() and window.advanced.unsaved.isHidden()


def test_a_removed_row_stays_removed(rig):
    window = rig.window()
    tab = window.advanced
    tab.mishears.rows[0].remove.click()
    window.save()
    assert rig.file()["advanced"][GAME]["mishears"] == {"Knicks": "Nyx"}
    assert rows(rig.window().advanced.mishears) == [("Knicks", "Nyx")]


def test_values_of_the_wrong_kind_are_not_touched(rig):
    local = config.local_path_for(rig.path)
    local.write_text('[advanced.star-citizen]\nmishears = 7\ninstructions = ["x"]\n'
                     'pronounce = { "MSR" = 5 }\n')
    window = rig.window()
    window.advanced.folder.setText("~/notes")
    window.save()
    assert rig.file()["advanced"][GAME] == {
        "mishears": 7, "instructions": ["x"], "pronounce": {"MSR": 5}, "knowledge_dir": "~/notes"}


# -- unsaved changes -------------------------------------------------------------------


def test_changes_survive_choosing_another_game(rig):
    window = rig.window()
    tab = window.advanced
    assert tab.title.text() == "For Star Citizen"
    tab.instructions.setPlainText("I haul.")
    assert tab.unsaved.text() == "Not saved yet."
    switch(window, "minecraft")
    assert tab.title.text() == "For Minecraft"
    assert tab.instructions.toPlainText() == "I build in creative."
    assert "your changes for Star Citizen" in tab.unsaved.text()
    tab.for_squad.setChecked(True)
    switch(window, GAME)
    assert tab.instructions.toPlainText() == "I haul."
    switch(window, "generic")
    window.save()
    out = rig.file()["advanced"]
    assert out[GAME]["instructions"] == "I haul."
    assert out["minecraft"] == {"knowledge_for_squad": True}
    assert "generic" not in out and tab.unsaved.isHidden()


@pytest.mark.parametrize("choice, closes, text", [
    ("save", True, "New."), ("discard", True, "I fly a Prospector."),
    ("", False, "I fly a Prospector.")])
def test_closing_asks_about_unsaved_changes(rig, monkeypatch, choice, closes, text):
    window = rig.window()
    asked = []
    monkeypatch.setattr(window, "_ask_unsaved", lambda n: asked.append(n) or choice)
    window.show()
    window.advanced.instructions.setPlainText("New.")
    window._close()
    assert asked == [0] and window.isVisible() is not closes
    assert rig.file()["advanced"][GAME]["instructions"] == text
    assert window.discarded is (choice == "discard")


def test_closing_asks_about_the_other_tabs_too_and_not_without_changes(rig, monkeypatch):
    window = rig.window()
    asked = []
    monkeypatch.setattr(window, "_ask_unsaved", lambda n: asked.append(n) or "")
    window.show()
    window._close()
    assert not asked and not window.isVisible()
    window.show()
    window.font_size.setValue(window.font_size.value() + 1)
    window._close()
    assert asked and window.isVisible()


def test_quitting_the_application_is_not_held_up(rig, monkeypatch):
    """`quit` closes the windows first, and one that refuses would cancel it: a stopped
    service would then hang until it is killed."""
    window = rig.window()
    monkeypatch.setattr(window, "_ask_unsaved", lambda n: pytest.fail("asked"))
    window.show()
    window.advanced.instructions.setPlainText("New.")
    app = QtWidgets.QApplication.instance()
    QtCore.QTimer.singleShot(50, app.quit)
    late = QtCore.QTimer(singleShot=True)
    late.timeout.connect(lambda: app.exit(7))
    late.start(3000)
    assert app.exec() == 0
    late.stop()


def test_a_discarded_window_is_made_anew(rig, monkeypatch):
    from gamehail.ui.tray import Tray

    cfg = config.load(rig.path)
    tray = Tray(cfg, NoEngine(cfg))
    tray.open_settings()
    window = tray._settings
    monkeypatch.setattr(window, "_ask_unsaved", lambda n: "discard")
    window.advanced.instructions.setPlainText("New.")
    window._close()
    tray.open_settings()
    assert tray._settings is not window
    assert tray._settings.advanced.instructions.toPlainText() == "I fly a Prospector."
    tray._settings.hide()
    tray.icon.hide()


# -- reset -----------------------------------------------------------------------------


def answer_box(monkeypatch, label):
    texts = []

    def run(box):
        texts.append(box.text() + " " + box.informativeText())
        next(b for b in box.buttons() if b.text() == label).click()

    monkeypatch.setattr(QtWidgets.QMessageBox, "exec", run)
    return texts


def test_clearing_asks_first_and_empties_this_game_only(rig, monkeypatch):
    window = rig.window()
    tab = window.advanced
    texts = answer_box(monkeypatch, "Keep them")
    tab.reset_button.click()
    assert "Star Citizen" in texts[0]
    assert tab.instructions.toPlainText() == "I fly a Prospector."

    answer_box(monkeypatch, "Clear")
    tab.reset_button.click()
    assert tab.draft() == Draft() and not tab.reset_button.isEnabled()
    assert rig.file()["advanced"][GAME]["instructions"]  # not before Save
    window.save()
    out = rig.file()["advanced"]
    assert out[GAME] == {"instructions": "", "mishears": {}, "later_version": "kept"}
    assert out["elden-ring"] == {"pronounce": {"Radahn": "Rah Dahn"}}
    assert config.load(rig.path).advanced["minecraft"]["instructions"]


# -- the word lists --------------------------------------------------------------------


def test_rows_by_keyboard(rig):
    window = rig.window()
    on_screen(window)
    table = window.advanced.pronounce
    first = table.rows[0]
    first.left.setFocus()
    QTest.keyClicks(first.left, "MSR")
    QTest.keyClick(first.left, Key.Key_Return)
    assert first.right.hasFocus()
    QTest.keyClicks(first.right, "Mercury")
    QTest.keyClick(first.right, Key.Key_Return)
    assert len(table.rows) == 2 and table.rows[1].left.hasFocus()
    QTest.keyClick(table.rows[1].left, Key.Key_Return)
    QTest.keyClick(table.rows[1].right, Key.Key_Return)
    assert len(table.rows) == 2  # an empty row is not followed by another
    QTest.keyClick(table.rows[1].right, Key.Key_Up)
    assert first.right.hasFocus()
    QTest.keyClick(first.right, Key.Key_Delete, QtCore.Qt.KeyboardModifier.ControlModifier)
    assert rows(table) == [("", "")] and table.rows[0].left.hasFocus()
    QTest.keyClick(table.rows[0].left, Key.Key_Delete, QtCore.Qt.KeyboardModifier.ControlModifier)
    assert len(table.rows) == 1  # there is always one to type in


def test_tab_goes_through_the_page_in_order(rig):
    window = rig.window()
    on_screen(window)
    tab = window.advanced
    tab.mishears.start_row()  # made last, but not reached last
    tab.instructions.setFocus()
    seen = []
    for _ in range(20):
        QTest.keyClick(QtWidgets.QApplication.focusWidget(), Key.Key_Tab)
        seen.append(QtWidgets.QApplication.focusWidget())
    m, p = tab.mishears, tab.pronounce
    expected = [w for row in m.rows for w in (*row.edits, row.remove)] + [
        m.add_button, *p.rows[0].edits, p.rows[0].remove, p.add_button, tab.folder, tab.pick,
        tab.question, tab.show_prompt, tab.reset_button]
    assert seen[:len(expected)] == expected


def test_duplicates_and_halves_are_marked_left_out_and_kept_on_screen(rig, monkeypatch):
    window = rig.window()
    tab = window.advanced
    tab.mishears.set_pairs((("Halsey", "Hull C"), ("halsey", "Hull A"), ("Knicks", ""),
                            ("  ", " "), ("Never  knight", "Neon")))
    note = tab.mishears.note.text()
    assert "“halsey” is in the list already" in note and "“Knicks” needs the other side" in note
    assert tab.mishears.rows[1].left.property("wrong")
    assert tab.mishears.rows[2].right.property("wrong")
    assert not tab.mishears.rows[2].left.property("wrong")
    assert tab.unfinished() == 2
    window.save()
    assert rig.file()["advanced"][GAME]["mishears"] == {"Halsey": "Hull C", "Never knight": "Neon"}
    assert window.status.text() == "Saved. 2 unfinished rows on the Advanced tab were left out."
    asked = []
    monkeypatch.setattr(window, "_ask_unsaved", lambda n: asked.append(n) or "")
    window._close()
    assert asked == [2]  # they are not gone without a word
    # A different spelling is a different entry for the voice.
    tab.pronounce.set_pairs((("MSR", "Mercury"), ("msr", "Mister")))
    assert tab.pronounce.note.isHidden()


def test_a_row_is_not_called_unfinished_while_it_is_typed(rig):
    window = rig.window()
    on_screen(window)
    table = window.advanced.pronounce
    table.rows[0].left.setFocus()
    QTest.keyClicks(table.rows[0].left, "MSR")
    assert table.note.isHidden()
    window.advanced.instructions.setFocus()
    pump(lambda: "“MSR” needs the other side" in table.note.text())


def test_long_lists_scroll_and_end(rig):
    window = rig.window()
    window.resize(900, 700)
    on_screen(window)
    table = window.advanced.mishears
    started = time.monotonic()
    table.set_pairs(tuple((f"heard {i}", f"meant {i}") for i in range(table.most - 1)))
    assert time.monotonic() - started < 1.5
    pump(seconds=0.1, must=False)
    assert table.area.height() < 8 * table.rows[0].height()
    assert "99 rows" in table.count.text() and "first 25" in table.note.text()
    table.add_button.click()
    pump(seconds=0.1, must=False)
    last = table.rows[-1]
    assert last.left.hasFocus()
    assert table.area.viewport().rect().contains(
        last.mapTo(table.area.viewport(), QtCore.QPoint(5, last.height() // 2)))
    assert not table.add_button.isEnabled()
    last.left.setText("x" * 81)
    last.right.setText("y")
    table._judge()
    assert "under 81 letters" in table.note.text() and "full" in table.note.text()


# -- the folder ------------------------------------------------------------------------


def test_what_the_folder_holds(tmp_path):
    folder = tmp_path / "notes"
    (folder / "sub").mkdir(parents=True)
    (folder / ".obsidian").mkdir()
    for name in ("a.md", "sub/b.txt", "c.png", "d.pdf", "README", ".e.md", ".obsidian/f.md"):
        (folder / name).write_text("x")
    (folder / "big.csv").write_text("x" * (notes.MAX_BYTES + 1))
    (tmp_path / "outside.md").write_text("x")
    (folder / "link.md").symlink_to(tmp_path / "outside.md")
    found = look_into(str(folder), tmp_path / "work")
    assert (found.path, found.count, found.fault) == (folder, 2, "")
    for part in ("3 not text (", ".pdf", ".png", "no ending", "1 over 256 KB", "2 hidden",
                 "1 a link to somewhere else"):
        assert part in found.skipped
    assert look_into(str(tmp_path / "gone"), tmp_path).fault == "The folder is not there."
    assert "full path" in look_into("notes", tmp_path).fault
    assert "Choose another" in look_into(str(folder / "sub"), folder).fault


def test_choosing_opening_and_clearing_the_folder(rig, monkeypatch):
    folder = rig.tmp / "my notes"
    folder.mkdir()
    (folder / "routes.md").write_text("x")
    opened = []
    monkeypatch.setattr(QtWidgets.QFileDialog, "getExistingDirectory", lambda *a: str(folder))
    monkeypatch.setattr(QtGui.QDesktopServices, "openUrl", lambda url: opened.append(url))
    window = rig.window()
    tab = window.advanced
    assert not tab.for_squad.isEnabled() and not tab.open_folder.isEnabled()
    tab.pick.click()
    pump(lambda: tab.folder_note.text() == "It can use 1 file.")
    tab.open_folder.click()
    assert opened[0].toLocalFile() == str(folder)
    assert "never comes from your notes" in tab.squad_note.text()
    tab.for_squad.click()
    assert "everyone on voice chat" in tab.squad_note.text()
    assert tab.patch()[GAME] == {"knowledge_dir": str(folder), "knowledge_for_squad": True}
    tab.clear_folder.click()
    assert tab.folder.text() == "" and tab.folder_note.isHidden()
    assert not tab.for_squad.isEnabled() and not tab.open_folder.isEnabled()


# -- trying ----------------------------------------------------------------------------


def test_a_question_is_tried_with_what_is_on_screen(attached):
    window, tab, fake = attached
    assert not tab.try_button.isEnabled()  # there is no question
    tab.instructions.setPlainText("I haul.")
    tab.pronounce.set_pairs((("SCU", "skoo"),))
    QTest.keyClicks(tab.question, "What does a Halsey carry?")
    QTest.keyClick(tab.question, Key.Key_Return)
    pump(lambda: not tab.result.isHidden())
    sent = tried(fake)[0]
    assert sent["game"] == GAME and sent["question"] == "What does a Halsey carry?"
    assert sent["advanced"] == {
        "instructions": "I haul.", "mishears": {"Halsey": "Hull C", "Knicks": "Nyx"},
        "pronounce": {"SCU": "skoo"}, "knowledge_dir": "", "knowledge_for_squad": False}
    assert tab.asked.text() == "Understood as: What does a Hull C carry?"
    assert tab.answer.text() == "It carries 4,608 SCU."
    assert tab.said.text() == "Spoken as: It carries 4,608 skoo."
    assert tab.used.text() == "Looked up: cargo (Hull C)\nNotes used: routes.md\nTook 4.2 s"
    assert tab.unsaved.text() == "Not saved yet."  # trying saves nothing
    assert "say" not in fake.commands() and "reload" not in fake.commands()


def test_try_turns_into_cancel(attached):
    window, tab, fake = attached
    fake.try_answers.clear()
    tab.question.setText("eta?")
    started = time.monotonic()
    tab.try_button.click()
    assert time.monotonic() - started < 0.3
    assert tab.try_button.text() == "Cancel" and "Thinking" in tab.try_note.text()
    tab.try_it()  # Enter again
    pump(lambda: tried(fake))
    tab.try_button.click()
    assert tab.try_note.text() == "Stopping…"
    pump(lambda: tab.try_button.text() == "Try")
    assert tab.try_note.text() == "Cancelled." and tab.result.isHidden()
    assert len(tried(fake)) == 1
    fake.try_answers.set()
    tab.try_button.click()
    pump(lambda: not tab.result.isHidden())


def test_a_stop_that_came_too_early_is_repeated(rig):
    class Late(NoEngine):
        stops = 0

        def stop_trying(self):
            self.stops += 1

        def try_question(self, question, game="", advanced=None):
            while self.stops < 2:
                time.sleep(0.01)
            raise EngineError("cancelled")

    engine = Late(config.load(rig.path))
    tab = rig.window(engine).advanced
    tab.question.setText("eta?")
    tab.try_it()
    tab.stop_trying()
    pump(lambda: tab.try_note.text() == "Cancelled.")


def test_closing_or_changing_game_ends_the_question(attached):
    window, tab, fake = attached
    for leave in (window._close, lambda: switch(window, "minecraft")):
        window.show()
        fake.try_answers.clear()
        tab.question.setText("eta?")
        tab.try_it()
        pump(lambda: fake._trying is not None)
        leave()
        pump(lambda: not tab._trying and fake._trying is None)
        assert tab.result.isHidden()


@pytest.mark.parametrize("error, says", [
    ("claude: Overloaded", "Claude could not answer: Overloaded."),
    ("no answer within 60 seconds", "No answer within 60 seconds."),
    ("a question is already being tried", "Another question is still being tried."),
    ("unknown cmd 'try'", "cannot try questions yet"),
])
def test_why_there_is_no_answer(attached, error, says):
    window, tab, fake = attached
    fake.replies["try"] = {"ok": False, "error": error}
    tab.question.setText("eta?")
    tab.try_button.click()
    pump(lambda: says in tab.try_note.text())
    assert tab.try_button.text() == "Try" and tab.try_button.isEnabled()


def test_without_an_engine_it_says_so(rig):
    engine = SocketEngine(rig.tmp / "nobody.sock")
    window = rig.window(engine)
    tab = window.advanced
    tab.question.setText("eta?")
    assert "not running" in tab.try_note.text() and not tab.try_button.isEnabled()
    window.set_engine("incompatible")
    assert "The other gamehail engine" in tab.try_note.text()
    window.set_engine("stalled")
    assert "does not answer" in tab.try_note.text()
    tab.show_prompt.click()  # the built-in part is in a file that is here
    assert "Star Citizen assistant" in tab.prompt.toPlainText()
    assert "while gamehail is running" in tab.prompt_note.text()


# -- the prompt ------------------------------------------------------------------------


def test_the_prompt_is_read_only_copied_whole_and_follows_the_edits(attached):
    window, tab, fake = attached
    assert tab.prompt.isHidden() and "prompt" not in fake.commands()
    tab.show_prompt.click()
    pump(lambda: "Added by you" in tab.prompt.toPlainText())
    assert tab.prompt.isReadOnly() and not tab.prompt.isHidden()
    tab.instructions.setPlainText("I haul now.")
    pump(lambda: "I haul now." in tab.prompt.toPlainText())
    tab.copy_prompt.click()
    copied = QtWidgets.QApplication.clipboard().text()
    assert copied == ("Answer in one short sentence.\nOres of this build not listed above: "
                      "Zorbium.\n\nThe player added the following.\nI haul now.")
    tab.show_prompt.click()
    assert tab.prompt.isHidden()


# -- words -----------------------------------------------------------------------------


def test_the_engines_warnings_are_put_in_the_tabs_words(attached):
    window, _tab, fake = attached
    fake.warnings = ["knowledge_dir: the folder is not there"]
    window.save()
    pump(lambda: window.status.text() == "Saved. Knowledge folder: the folder is not there.")


def test_spoken_is_what_the_voice_does():
    table = {"Hull C": "Hull See", "Nyx": "Nicks", "Nyx III": "Nicks Three", "aUEC": "credits"}
    for text in ("A Hull C, not a Hull CC.", "Nyx III and Nyx", "9 aUEC auec", ""):
        assert advancedtab.spoken(text, table) == tts.respell(text, table)
    assert advancedtab.spoken("x", {}) == "x"


def test_lookups_in_words():
    assert lookup_words("uex_commodity_prices", {"name": "laranite", "limit": 3, "all": True}) == (
        "commodity prices (laranite, 3)")
    assert lookup_words("status", {}) == "status"
