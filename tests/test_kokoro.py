"""Kokoro voices sit beside piper's, and a failure there must still be spoken."""

from __future__ import annotations

import pytest

from gamehail import gamemodules, kokoro, voices
from gamehail.config import TtsChannel, TtsConfig
from gamehail.tts import Speaker, respell


@pytest.fixture
def voice_dir(tmp_path, monkeypatch):
    monkeypatch.setattr(voices, "voices_dir", lambda: tmp_path)
    (tmp_path / "af_heart.kokoro").write_text("x")
    (tmp_path / "joe.onnx").write_bytes(b"x")
    (tmp_path / "joe.onnx.json").write_text('{"audio": {"sample_rate": 22050}}')
    return tmp_path


def speaker(voice_dir, **kw):
    return Speaker(TtsConfig(voice_model=voice_dir / "af_heart.kokoro",
                             channels=[TtsChannel(name="me")], **kw))


def test_kokoro_voices_are_listed_with_piper_voices(voice_dir):
    assert [v.name for v in voices.installed()] == ["af_heart.kokoro", "joe.onnx"]


def test_kokoro_voice_is_rendered_by_kokoro(voice_dir, monkeypatch):
    seen = []
    monkeypatch.setattr(kokoro.KokoroEngine, "synth",
                        lambda self, text, voice, scale: seen.append((text, voice, scale)) or b"pcm")
    spk = speaker(voice_dir, length_scale=1.1)
    assert spk._render("Hi.", voice_dir / "af_heart.kokoro") == (b"pcm", 24000)
    assert seen == [("Hi.", "af_heart", 1.1)]


def test_kokoro_failure_falls_back_to_piper_at_its_own_rate(voice_dir, monkeypatch):
    def broken(self, *_a):
        raise RuntimeError("model missing")
    monkeypatch.setattr(kokoro.KokoroEngine, "synth", broken)
    monkeypatch.setattr(Speaker, "_synth", lambda self, text, voice: voice.name.encode())
    spk = speaker(voice_dir)
    assert spk._render("Hi.", voice_dir / "af_heart.kokoro") == (b"joe.onnx", 22050)


def test_respell_whole_words_longest_first():
    table = {"aUEC": "Ay U E C", "Nyx I": "Nyx One", "Nyx III": "Nyx Three"}
    assert respell("7,029 aUEC on Nyx III, not Nyx I.", table) == (
        "7,029 Ay U E C on Nyx Three, not Nyx One.")
    assert respell("Nyx Is big", table) == "Nyx Is big"
    assert respell("same", {}) == "same"


def test_star_citizen_module_carries_its_respellings():
    assert gamemodules.discover()["star-citizen"].pronounce["aUEC"] == "Ay U E C"
