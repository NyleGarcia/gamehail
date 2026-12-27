"""The info card in the game: which one is up, where, and what is on it.

Placing is tested as on X11, where a window may place itself. On Wayland the compositor does
it, which the offscreen platform has none of; docs/ui.md says how that was checked.
"""

from __future__ import annotations

import json
import os
import re
from pathlib import Path

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtGui, QtTest, QtWidgets  # noqa: E402

from gamehail.config import OverlayConfig  # noqa: E402
from gamehail.overlay import Overlay  # noqa: E402
from gamehail.ui import infocard, theme  # noqa: E402

PAGE = Path(__file__).parents[1] / "rust/crates/gamehaild/assets/obs.html"


def row(label, value, group="stats", **more):
    return {"group": group, "label": label, "value": value, "to": "", "estimated": False,
            "detail": "", "tone": "plain", "values": [], **more}


def figure(value, label, **more):
    return {"value": value, "label": label, "detail": "", "tone": "plain", "estimated": False,
            **more}


RIFLE = {
    "version": 1, "id": "model k2 rifle", "kind": "weapon", "name": "Model-K2 Rifle",
    "tier": "rare", "subtitle": "Rifle, medium", "aside": "Size 2", "nearest_to": "",
    "figures": [figure("154", "DPS"), figure("185", "max craft", tone="better")],
    "columns": [],
    "rows": [row("Fire rate", "560", to="627 rpm"), row("Range", "1,100 m"),
             row("Battery", "55 shots"), row("Loot", "Medium boxes", "sources"),
             row("Buy for", "5,409 aUEC", "prices", detail="Cubby, Area 18", tone="price")],
    "notes": ["A note."], "build": "1", "prices": None, "footer": "Game data 1",
    "partial": False,
}
ORE = {**RIFLE, "id": "ore", "name": "Quantainium", "tier": "legendary", "aside": "",
       "figures": [figure("170,000", "Sells for", detail="aUEC at TDD", tone="price")]}
VERSUS = {**RIFLE, "id": "a b", "name": "A vs B", "tier": "", "figures": [],
          "columns": ["A", "B"], "rows": [row("DPS", "", values=["1", ""])]}
CRAFTED = {**VERSUS, "id": "p8 k2", "name": "P8-AR Rifle vs Model-K2 Rifle",
           "columns": ["P8-AR Rifle", "Model-K2 Rifle"],
           "rows": [row("DPS", "", values=["176", "154"], to_values=["202", "185"], best=0,
                        best_to=0),
                    row("Damage per shot", "", values=["45", "16.5"], to_values=["", "~17.7"],
                        best=0, best_to=None),
                    row("Mass, kg", "", values=["2.4", "3.2"], to_values=[], best=None),
                    row("Buy for, aUEC", "", "prices", values=["", "5,409*"], tone="price",
                        best=None)]}
# What it is first, then a table with a heading over each group.
SITE = {**RIFLE, "id": "site", "kind": "site", "name": "Liberated Stronghold Sigma", "tier": "",
        "figures": [], "columns": ["Per slot", "At least one"],
        "rows": [row("Held by", "First Legion", detail="hostile by default", tone="old"),
                 row("Position", "32.037° N 3.855° W"),
                 row("S1 Uncommon, 6 slots", "", "pool 1"),
                 row("Polar cooler", "", "pool 1", values=["20%", "74%"]),
                 row("Fierell Cascade power plant", "", "pool 1", values=["20%", "74%"]),
                 row("S1 Rare, 4 slots", "", "pool 2"),
                 row("Glacier cooler", "", "pool 2", values=["14%", "46%"])]}


@pytest.fixture(scope="module", autouse=True)
def app():
    yield QtWidgets.QApplication.instance() or QtWidgets.QApplication([])


@pytest.fixture
def overlay(app):
    box = Overlay(OverlayConfig(corner="top-left"))
    yield box
    box.hide()
    box.deleteLater()
    app.processEvents()


def ask(overlay, question="what about it"):
    overlay.handle("status", "listening")
    overlay.handle("status", f"» {question}")
    overlay.handle("answer", "")


def answer(overlay, card=RIFLE, text="It does 154."):
    ask(overlay)
    overlay.handle("append", text)
    overlay.handle("card", json.dumps(card) if card else "")
    overlay.handle("answer", text)


def up(overlay):
    """The name on the card that can be seen, or None."""
    card = overlay.card
    return card.picture.words()[0] if card.isVisible() else None


# -- which card ----------------------------------------------------------------------


def test_the_card_comes_with_the_answer_and_goes_with_the_next_question(overlay):
    ask(overlay)
    assert up(overlay) is None
    overlay.handle("append", "It does")
    overlay.handle("card", json.dumps(RIFLE))
    assert up(overlay) == "Model-K2 Rifle"
    overlay.handle("answer", "It does 154.")
    assert up(overlay) == "Model-K2 Rifle"
    overlay.handle("status", "listening")
    assert up(overlay) is None
    overlay.handle("status", "» and the next one")
    overlay.handle("answer", "")
    overlay.handle("append", "No")
    assert up(overlay) is None  # not the last answer's, while this one has none yet


def test_a_card_opens_nothing_by_itself(overlay):
    overlay.handle("card", json.dumps(RIFLE))
    assert not overlay.isVisible() and up(overlay) is None
    answer(overlay)
    overlay._hide_timer.timeout.emit()  # its time is up
    assert not overlay.isVisible() and up(overlay) is None
    overlay.handle("card", json.dumps({**RIFLE, "name": "More of it"}))
    assert not overlay.isVisible() and up(overlay) is None


def test_the_same_card_is_replaced_when_there_is_more_and_taken_away_for_none(overlay):
    answer(overlay, {**RIFLE, "rows": [], "partial": True})
    small = overlay.card.height()
    overlay.handle("card", json.dumps(RIFLE))
    assert overlay.card.height() > small
    overlay.handle("card", "")
    assert overlay.isVisible() and up(overlay) is None


def test_the_running_answer_gets_its_card_back_when_a_question_comes_to_nothing(overlay):
    ask(overlay)
    overlay.handle("append", "It does")
    overlay.handle("status", "listening")
    overlay.handle("card", json.dumps(RIFLE))
    assert up(overlay) is None
    overlay._check_key()
    overlay._check_key()
    assert overlay.body.text() == "It does" and up(overlay) == "Model-K2 Rifle"


def test_show_last_brings_the_card_of_that_answer(overlay):
    answer(overlay, ORE)
    last = {"question": "q", "answer": "a"}
    overlay.handle("show_last", json.dumps({**last, "card": RIFLE}))
    assert overlay.pinned and up(overlay) == "Model-K2 Rifle"
    overlay.handle("card", json.dumps({**RIFLE, "name": "Filled in"}))
    assert up(overlay) == "Filled in"
    overlay.handle("show_last", json.dumps(last))
    assert overlay.isVisible() and up(overlay) is None
    overlay.handle("hide", "")
    assert up(overlay) is None


def test_errors_notices_and_the_move_box_have_none(overlay):
    answer(overlay, RIFLE, "[backend error] gone")
    assert overlay.panel.state == "error" and up(overlay) is None
    answer(overlay)
    overlay.show_for_moving()
    assert up(overlay) is None


@pytest.mark.parametrize("payload", ["{", "[]", "7", '{"id": "x"}', '{"name": 3}'])
def test_what_is_not_a_card_is_no_card(overlay, payload):
    ask(overlay)
    overlay.handle("append", "text")
    overlay.handle("card", payload)
    assert overlay.isVisible() and up(overlay) is None


def test_keys_that_are_missing_or_of_another_kind_do_no_harm(overlay):
    odd = {"name": "Odd", "tier": 5, "figures": [None, {}], "notes": [3, "n"],
           "columns": ["A", None], "rows": [{"values": None}, "x"]}
    answer(overlay, odd)
    assert up(overlay) == "Odd"


# -- the switch and the mouse ----------------------------------------------------------


def test_it_can_be_switched_off_while_it_is_up(overlay):
    answer(overlay)
    overlay.cfg.card = False
    overlay.handle("overlay_config", "")
    assert overlay.isVisible() and up(overlay) is None
    overlay.cfg.card = True
    overlay.handle("overlay_config", "")
    assert up(overlay) == "Model-K2 Rifle"


def test_a_right_click_on_the_card_hides_the_card_alone_until_the_next_answer(overlay):
    answer(overlay)
    dismissed = []
    overlay.dismissed.connect(lambda: dismissed.append(1))
    QtTest.QTest.mouseClick(overlay.card, QtCore.Qt.MouseButton.RightButton)
    overlay.handle("card", json.dumps({**RIFLE, "footer": "more"}))
    assert overlay.isVisible() and up(overlay) is None and not dismissed
    answer(overlay)
    assert up(overlay) == "Model-K2 Rifle"


def test_a_right_click_on_the_answer_takes_both(overlay):
    answer(overlay)
    QtTest.QTest.mouseClick(overlay, QtCore.Qt.MouseButton.RightButton)
    assert not overlay.isVisible() and up(overlay) is None


def test_it_never_takes_the_keyboard(overlay):
    answer(overlay)
    flags = overlay.card.windowFlags()
    assert flags & QtCore.Qt.WindowType.WindowDoesNotAcceptFocus
    assert flags & QtCore.Qt.WindowType.ToolTip == QtCore.Qt.WindowType.ToolTip
    assert overlay.card.testAttribute(QtCore.Qt.WidgetAttribute.WA_ShowWithoutActivating)


# -- where ---------------------------------------------------------------------------


def screen():
    return QtGui.QGuiApplication.primaryScreen().availableGeometry()


def test_it_is_under_the_box_which_keeps_its_size_and_place(overlay):
    answer(overlay, None)
    before = overlay.geometry()
    answer(overlay)
    assert overlay.geometry() == before
    card = overlay.card.geometry()
    assert card.left() == before.left() and card.width() == 23 * overlay.cfg.font_size
    assert 0 < card.top() - before.bottom() < overlay.cfg.font_size + 2


def test_it_stays_clear_of_an_answer_that_grows(overlay):
    ask(overlay)
    for _ in range(12):
        overlay.handle("append", "some more words of it ")
        overlay.handle("card", json.dumps(RIFLE))
        assert not overlay.card.geometry().intersects(overlay.geometry())


def test_it_goes_where_the_box_is_dragged_and_above_it_at_the_bottom(overlay):
    answer(overlay)
    overlay._user_moved = True
    overlay.move(50, 90)
    assert overlay.card.x() == 50 and overlay.card.y() > 90
    overlay.move(50, screen().bottom() - overlay.height())
    assert overlay.card.geometry().bottom() < overlay.y()
    assert overlay.card.picture.left_out == 0


@pytest.mark.parametrize("size", [11, 15, 22, 30, 40])
@pytest.mark.parametrize("y", [0, 0.3, 0.5, 0.9])
def test_it_is_always_on_the_screen_and_never_on_the_answer(overlay, size, y):
    overlay.cfg.font_size = size
    many = {**RIFLE, "rows": [row(f"Line {i}", "value " * 6, "stats" if i < 6 else "prices",
                                  detail="small print") for i in range(12)]}
    answer(overlay, many)
    overlay._user_moved = True
    overlay.move(0, round(y * (screen().height() - overlay.height())))
    card = overlay.card
    if card.isVisible():
        assert screen().contains(card.geometry())
        assert not card.geometry().intersects(overlay.geometry())
        assert card.height() == card.picture.height
    else:
        assert infocard.compose(many, size, card.width(), 150) is None


def test_a_narrow_box_has_a_card_no_wider(overlay):
    overlay.cfg.width = 320
    overlay.cfg.font_size = 20
    answer(overlay)
    assert overlay.card.width() == 320


# -- what is on it ---------------------------------------------------------------------


def compose(card, size=15, width=345, room=None):
    return infocard.compose(card, size, width, room)


def test_everything_on_the_card_is_on_the_picture():
    words = compose({**RIFLE, "nearest_to": "K3 rifle"}).words()
    for text in ("Model-K2 Rifle", "Rifle, medium", "Size 2", "Rare",
                 "Nearest match for “K3 rifle”", "154  DPS", "185  max craft", "Fire rate",
                 "560 → 627 rpm", "5,409 aUEC", "Cubby, Area 18", "A note.", "Game data 1"):
        assert text in words
    words = compose(ORE).words()
    assert "170,000" in words and "aUEC at TDD" in words and "Legendary" in words
    assert compose(VERSUS).words()[2:7] == ["Size 2", "A", "B", "1", "–"]


def test_things_compared_show_what_crafting_makes_of_each_and_which_is_best():
    picture = compose(CRAFTED, width=infocard.WIDE * 15)
    words = picture.words()
    for text in ("176 → 202", "154 → 185", "45", "16.5 → ~17.7", "2.4", "–", "5,409*"):
        assert text in words

    def runs(text):
        layout = next(layout for layout, _ in picture.texts if layout.text() == text)
        return [(run.format.font().bold(), run.format.foreground().color().name())
                for run in layout.formats()]

    # The best stands out and the other stands back; what is crafted is green.
    assert runs("176 → 202") == [(True, theme.TEXT), (True, theme.GREEN)]
    assert runs("154 → 185") == [(False, theme.QUIET), (False, theme.GREEN)]
    assert runs("2.4") == [(False, theme.TEXT)]
    assert runs("5,409*") == [(False, theme.AMBER)]
    # Two with crafting take the room of three.
    assert infocard._wide(CRAFTED) and not infocard._wide(VERSUS)
    assert infocard._wide({**VERSUS, "columns": ["A", "B", "C"]})


def test_a_long_card_loses_lines_evenly_and_says_so():
    whole = compose(RIFLE)
    last = whole
    for room in range(whole.height, 60, -10):
        picture = compose(RIFLE, room=room)
        if picture is None:
            break
        assert picture.height <= room and picture.left_out >= last.left_out
        words = picture.words()
        assert "154  DPS" in words and "Model-K2 Rifle" in words
        if picture.left_out == 2:  # those of the longest group
            assert "Medium boxes" in words and "5,409 aUEC" in words
            assert "2 more lines, no room here" in words
        last = picture
    assert last.left_out == len(RIFLE["rows"])
    assert compose(RIFLE, room=60) is None


@pytest.mark.parametrize("size", [11, 15, 26, 40])
@pytest.mark.parametrize("card", [RIFLE, ORE, VERSUS, CRAFTED, SITE, {
    **RIFLE, "name": "Extraordinarily " * 9, "aside": "Manufacturer of things " * 4,
    "figures": [figure("1,234,567,890", "a long label for it"),
                figure("9,876,543,210", "another one", tone="better")],
    "rows": [row("A label of many words here", "Agricium" * 9, to="Hadanite " * 30,
                 detail="somewhere " * 40)]}], ids=lambda c: c["name"][:12])
def test_no_text_leaves_the_card_or_meets_another(size, card):
    picture = compose(card, size, 23 * size)
    boxes = [layout.boundingRect().translated(at) for layout, at in picture.texts]
    found = []
    for (layout, at), box in zip(picture.texts, boxes):
        natural = [layout.lineAt(i).naturalTextRect().translated(at)
                   for i in range(layout.lineCount())]
        for line in natural:
            assert line.left() >= picture.pad - 1
            assert line.right() <= picture.width - picture.pad + 2
            assert 0 <= line.top() and line.bottom() <= picture.height
        found.append(natural)
    for i, one in enumerate(found):
        for other in found[i + 1:]:
            for a in one:
                for b in other:
                    across = min(a.right(), b.right()) - max(a.left(), b.left())
                    # Lines are set closer than the font's full height, not than its text.
                    assert across <= 1 or min(a.bottom(), b.bottom()) - max(
                        a.top(), b.top()) <= 0.3 * min(a.height(), b.height())


def test_a_table_has_the_lines_over_it_and_a_heading_over_each_group():
    picture = compose(SITE, width=infocard.WIDE * 15)
    words = picture.words()
    # The lines before the first with values are drawn as on any card, above the table.
    assert words[3:7] == ["Held by", "First Legion", "hostile by default", "Position"]
    assert "–" not in words

    def at(text):
        layout, place = next((layout, at) for layout, at in picture.texts
                             if layout.text() == text)
        return layout, place

    def runs(text):
        return [(run.format.font().weight(), run.format.foreground().color().name())
                for run in at(text)[0].formats()]

    # The first heading stands in the line of the column names, level with them; the next
    # one has a line of its own, under the line between the groups.
    first, heads = at("S1 Uncommon, 6 slots")[1], at("Per slot")[1]
    assert first.y() == heads.y() and first.x() == picture.pad
    assert runs("S1 Uncommon, 6 slots") == runs("At least one") == [(600, theme.TEXT)]
    assert runs("S1 Rare, 4 slots") == [(600, theme.TEXT)]
    assert runs("Polar cooler") == [(400, theme.QUIET)]
    second = at("S1 Rare, 4 slots")[1].y()
    assert len(picture.rules) == 4  # under the name, over the table, between pools, the foot
    assert at("Fierell Cascade power plant")[1].y() < picture.rules[2] < second
    assert runs("First Legion") == [(400, theme.RED)]
    # A long label has the room the short values leave it: one line, as on the page.
    assert at("Fierell Cascade power plant")[0].lineCount() == 1
    # A table with headings is a list of things by name: it takes the wide card.
    assert infocard._wide(SITE) and not infocard._wide({**SITE, "columns": []})
    assert not infocard._wide({**SITE, "rows": SITE["rows"][3:5]})


def test_wrapped_text_does_not_end_in_a_lone_word():
    long = {**RIFLE, "rows": [row("Craft from", "Agricium, Hadanite, Pressurized Ice")]}
    layout = next(layout for layout, _ in compose(long).texts if "Agricium" in layout.text())
    last = layout.lineAt(layout.lineCount() - 1)
    assert layout.lineCount() == 2
    assert layout.text()[last.textStart():].strip() == "Pressurized Ice"


def test_nothing_is_drawn_while_nothing_changes(app, overlay, monkeypatch):
    drawn = []
    monkeypatch.setattr(infocard, "draw", lambda *a: drawn.append(1))
    answer(overlay)
    app.processEvents()
    assert drawn
    drawn.clear()
    overlay.handle("card", json.dumps(RIFLE))  # the same again
    overlay.handle("overlay_config", "")
    QtTest.QTest.qWait(150)
    assert not drawn
    assert not overlay.card.findChildren(QtCore.QTimer)


def test_crafted_values_of_another_kind_and_text_of_spaces_only_do_no_harm():
    odd = {"name": "Odd", "columns": ["A", "B"],
           "rows": [{"label": "DPS", "values": ["1", "2"], "to_values": 5}]}
    assert not infocard._wide(odd)
    assert compose(odd) is not None
    assert not infocard._wide({"name": "Odd", "columns": 3, "rows": []})
    pen = infocard._Pen(15, 345)
    for blank, width in (("\u2028", 300), ("\t\t\t", 60), ("\u00a0" * 40, 60)):
        assert pen.put([(blank, pen.font(), theme.TEXT)], 0, 0, width) > 0


# -- one design --------------------------------------------------------------------------


def test_the_page_for_obs_has_the_same_colours_and_measures():
    page = PAGE.read_text()
    colours = dict(re.findall(r"--(\w+): (#[0-9a-f]{6})", page.partition("}")[0]))
    assert {name: colours[name] for name in theme.TIERS} == theme.TIERS
    assert {name: colours[name] for name in infocard.TONES} == infocard.TONES
    assert (colours["panel"], colours["text"], colours["quiet"], colours["line"]) == (
        theme.PANEL, theme.TEXT, theme.QUIET, theme.LINE)
    # Only the crafted value that is best is bold, as `_table` has it, whatever the column's
    # own value is; a group's line has the same room above it as below.
    # A heading of a table is drawn as the column names are, at the left.
    for rule in ("td .better { font-weight: 400; } td .better.best { font-weight: 700; }",
                 "th.head, td.head { color: var(--text); font-weight: 600; font-size: .9rem; "
                 "text-align: left; }",
                 "tr.next td { padding-top: .6rem; }",
                 "tr:has(+ tr.next) td { padding-bottom: .6rem; }"):
        assert rule in page
    assert "padding-top: .08rem; padding-bottom" not in page
    for rule in (f"width: {infocard.WIDTH}rem", f"#card.wide {{ width: {infocard.WIDE}rem",
                 f"h1 {{ font-size: {infocard.NAME}rem",
                 f".figure {{ font-size: {infocard.FIGURE}rem"):
        assert rule in page


# -- a place of its own ----------------------------------------------------
@pytest.fixture
def apart(app):
    box = Overlay(OverlayConfig(corner="top-left", card_place="own"))
    yield box
    box.hide()
    box.card.hide()
    box.card.deleteLater()
    box.deleteLater()
    app.processEvents()


def test_in_its_own_place_the_box_does_not_move_it(apart):
    ask(apart)
    apart.handle("append", "This.")
    apart.handle("card", json.dumps(RIFLE))
    card = apart.card
    assert card.isVisible() and card.parentWidget() is None
    assert card.windowTitle() == infocard.OWN_TITLE
    place, size = card.pos(), card.size()
    apart.move(300, 300)
    assert card.pos() == place
    apart.handle("card", json.dumps(ORE))        # another height, the same window
    assert (card.pos(), card.size()) == (place, size)
    assert card.mask().boundingRect().height() == card.picture.height < size.height()
    apart.handle("hide", "")
    assert not card.isVisible()


def test_both_can_be_placed_in_one_go(apart):
    apart.handle("move_overlay", "")
    assert apart.isVisible() and apart.card.isVisible()
    apart.card.dragging.emit(True)
    assert apart._hide_timer.remainingTime() > 30_000
    apart.card.dragging.emit(False)
    assert 5_000 < apart._hide_timer.remainingTime() < 15_000
    apart.card.finished.emit()
    assert not apart.isVisible() and not apart.card.isVisible()


def test_the_place_can_be_changed_while_it_runs(overlay):
    overlay.handle("move_overlay", "")
    assert not overlay.card.isVisible()          # under the answer: nothing to place
    overlay.cfg.card_place = "own"
    overlay.apply_config()
    assert overlay.card.isVisible() and overlay.card.parentWidget() is None
    overlay.cfg.card_place = "under"
    overlay.apply_config()
    assert overlay.card.parentWidget() is overlay and not overlay.card.isVisible()
