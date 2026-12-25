"""Where the overlay windows were dragged to goes into KWin's rules, and nothing else does."""

import json
import os

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
pytest.importorskip("PyQt6")

from gamehail.ui import kwinplace  # noqa: E402


def test_each_window_goes_to_its_own_rule():
    places = {"gamehail-overlay": [10, -20], "gamehail-info-card": [300, 40]}
    assert [c[4:] for c in kwinplace.commands(json.dumps(places))] == [
        ["gamehail-overlay", "--key", "position", "10,-20"],
        ["gamehail-info-card", "--key", "position", "300,40"]]


@pytest.mark.parametrize("sent", ["", "[]", "null", '{"other": [1, 2]}',
                                  '{"gamehail-overlay": "1,2"}',
                                  '{"gamehail-overlay": [1]}',
                                  '{"gamehail-overlay": ["$(x)", 2]}'])
def test_anything_else_on_the_bus_is_ignored(sent):
    assert kwinplace.commands(sent) == []
