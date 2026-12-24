"""Whisper only ever sees ~220 prompt tokens; the vocabulary has to be cut to fit."""

from gamehail import gamemodules
from gamehail.config import SttConfig
from gamehail.stt import PROMPT_TOKEN_BUDGET, Transcriber, fit_vocabulary


def words(text: str) -> int:
    return len(text.split())


def test_keeps_a_prefix_that_fits_the_budget():
    kept, used = fit_vocabulary(["a", "b", "c", "d"], words, budget=3)
    assert kept == ["a", "b"]          # 1 for the leading space + one token per term
    assert used == 3


def test_stops_at_the_first_term_that_does_not_fit():
    """A prefix, never a pick-and-mix: a short term after a long one is not pulled
    forward, so what is heard can be read straight off the module file."""
    kept, _ = fit_vocabulary(["one", "a very long term indeed", "two"], words, budget=3)
    assert kept == ["one"]


def test_prompt_is_never_the_whole_vocabulary():
    vocabulary = gamemodules.discover()["star-citizen"].vocabulary
    stt = Transcriber(SttConfig(vocabulary=list(vocabulary)))
    prompt = stt.initial_prompt
    assert prompt is not None
    assert stt._count_tokens(prompt) <= PROMPT_TOKEN_BUDGET * 2  # unloaded-model estimate
    assert len(prompt) < 2000
    # the words that tools match exactly must be the ones that survive the cut
    assert prompt.startswith("Quantainium, ")
    assert "Ouratite" in prompt and "Sadaryx" in prompt and "Pouchweed" in prompt


def test_star_citizen_vocabulary_teaches_the_game_spelling():
    vocabulary = gamemodules.discover()["star-citizen"].vocabulary
    assert "Quantainium" in vocabulary
    assert "quantanium" not in vocabulary
