"""The theme's promises: contrast, one source for every colour, and a still backdrop."""

from __future__ import annotations

import os
import re

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

pytest.importorskip("PyQt6")

from PyQt6 import QtCore, QtGui, QtSvg, QtWidgets  # noqa: E402

from gamehail.config import OverlayConfig  # noqa: E402
from gamehail.ui import theme  # noqa: E402


@pytest.fixture
def themed():
    app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
    before = app.style().objectName(), app.palette(), app.styleSheet()
    theme.apply(app)
    yield app
    app.setStyleSheet(before[2])
    app.setStyle(before[0])
    app.setPalette(before[1])


def channels(colour):
    return [int(colour[i:i + 2], 16) for i in (1, 3, 5)]


def luminance(colour):
    rgb = [c / 255 for c in channels(colour)]
    r, g, b = (c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    low, high = sorted((luminance(a), luminance(b)))
    return (high + 0.05) / (low + 0.05)


def over(front, behind, alpha):
    mixed = (round(f * alpha + b * (1 - alpha))
             for f, b in zip(channels(front), channels(behind)))
    return "#" + "".join(f"{c:02x}" for c in mixed)


@pytest.mark.parametrize("opacity", [OverlayConfig().opacity, theme.MIN_OPACITY])
@pytest.mark.parametrize("scene", ["#ffffff", "#000000"])
def test_the_overlay_is_readable_over_any_scene(opacity, scene):
    panel = over(theme.PANEL, scene, opacity)
    assert contrast(theme.TEXT, panel) >= 7
    for label in {theme.QUIET, *theme.STATES.values()}:
        assert contrast(label, panel) >= 4.5, label


@pytest.mark.parametrize("surface", [
    theme.VOID, theme.WELL, theme.CARD, theme.RAISED, theme.RAISED_HOVER, theme.SELECTED])
def test_text_in_the_windows_is_readable(surface):
    assert contrast(theme.TEXT, surface) >= 7
    for label in (theme.QUIET, theme.ACCENT, theme.AMBER, theme.GREEN, theme.RED):
        assert contrast(label, surface) >= 4.5, label


def test_controls_can_be_made_out():
    assert contrast(theme.VOID, theme.ACCENT) >= 7  # the filled button's text and ticks
    for surface in (theme.CARD, theme.WELL, theme.RAISED):
        assert contrast(theme.EDGE, surface) >= 3  # outlines
        assert contrast(theme.ACCENT, surface) >= 3  # focus rings
        assert contrast(theme.OFF, surface) >= 3  # disabled, but still legible
    assert contrast(theme.TEXT, theme.ACCENT) < contrast(theme.VOID, theme.ACCENT)


def test_icons_exist_draw_and_use_the_tokens(themed):
    tokens = {v for v in vars(theme).values() if isinstance(v, str) and v.startswith("#")}
    sheet = theme.stylesheet(themed.font())
    used = set(re.findall(r"url\((.+?)\)", sheet))
    assert len(used) == 6
    for path in used:
        assert QtSvg.QSvgRenderer(path).isValid()
        assert set(re.findall(r"#\w{6}", open(path).read())) <= tokens
    assert set(re.findall(r"#\w{6}", sheet)) <= tokens


def test_every_colour_in_the_ui_comes_from_the_theme():
    """The preview's two scenes are the exception: they stand for the game."""
    root = theme.ICONS.parent
    allowed = {"#f2efe6", "#05070b"}
    for path in (root.parent / "overlay.py", *root.glob("*.py")):
        if path.name != "theme.py":
            assert set(re.findall(r"#[0-9a-fA-F]{6}\b", path.read_text())) <= allowed, path


def test_controls_grow_with_the_font(themed):
    def height(points):
        font = QtGui.QFont(themed.font())
        font.setPointSizeF(points)
        box = QtWidgets.QComboBox()
        box.setFont(font)
        box.setStyleSheet(theme.stylesheet(font))
        return box.sizeHint().height(), QtGui.QFontMetrics(font).height()

    for points in (9, 20):
        control, line = height(points)
        assert line < control < line * 2.2


def test_the_backdrop_is_made_once_per_size(themed, monkeypatch):
    made = []
    real = theme.space
    monkeypatch.setattr(theme, "space", lambda *a: made.append(a) or real(*a))

    class Window(theme.SpaceWindow, QtWidgets.QWidget):
        pass

    window = Window()
    window.resize(300, 200)
    for _ in range(3):
        window.grab()
    assert len(made) == 1
    window.resize(320, 200)
    window.grab()
    assert len(made) == 2


def test_the_sky_is_always_the_same_one(themed):
    small, large = (theme.space(QtCore.QSize(w, 900)).toImage() for w in (300, 500))
    assert small.copy(0, 0, 300, 400) == large.copy(0, 0, 300, 400)
