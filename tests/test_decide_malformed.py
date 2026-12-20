"""A malformed decision answer must be a ValueError, not KeyError/TypeError.

The deciders treat model output as untrusted input: every other bad value
(wrong type, out-of-range number, unknown choice) is already reported as
ValueError, which callers such as the control channel forward verbatim.
Missing or malformed fields escaped as KeyError/TypeError/AttributeError
instead, so the real reason was replaced by a generic failure message.
"""

import asyncio

import pytest

from freefall.decide.base import Question
from freefall.decide.structured import StructuredDecider, answers

Q = Question("done", "predicate", "Is it done?")


class Reply:
    name = "fixture"

    def __init__(self, raw):
        self.raw = raw

    async def stream(self, messages, *, images=(), max_tokens=0):
        yield self.raw


def decide(reply):
    return asyncio.run(StructuredDecider(Reply(reply)).decide([Q]))


@pytest.mark.parametrize(
    "reply",
    [
        '{"answers": [{"name": "done"}]}',  # no probability
        '{"answers": [{"name": "done", "type": "predicate"}]}',  # no probability
        '{"answers": [{"name": "done", "type": "predicate", "probabilities": "x"}]}',
        '{"answers": [{"name": "done", "type": "predicate", "probabilities": [{"value": "a"}]}]}',
        '{"answers": [42]}',  # a row that is not an object
        '{"answers": {"done": {"type": "predicate", "probability": 0.5}}}',  # not a list
        '{"no_answers": []}',  # no answers key
    ],
)
def test_malformed_decider_reply_is_a_value_error(reply):
    with pytest.raises(ValueError):
        decide(reply)


@pytest.mark.parametrize(
    "rows",
    [
        [{}],
        [{"name": "done"}],
        [{"name": "done", "type": "predicate"}],
        [{"name": "done", "type": "predicate", "probabilities": "x"}],
        [{"name": "done", "type": "predicate", "probabilities": [{"value": "a"}]}],
        ["not a row"],
    ],
)
def test_answers_rejects_malformed_rows_with_value_error(rows):
    with pytest.raises(ValueError):
        answers([Q], rows, "fixture", 0.0)


@pytest.mark.parametrize(
    "entries",
    [
        [("blue", 0.8), ("green", 0.2), ("blue", 0.1)],
        [("blue", 0.1), ("green", 0.2), ("blue", 0.8)],
        [("blue", 0.8), ("green", 0.2), ("blue", 0.8)],
        [("blue", 0.8), ("blue", 0.2)],  # right length, missing green
    ],
)
def test_choice_rejects_repeated_options_in_probability_list(entries):
    q = Question("color", "choice", "Which color?", options=["blue", "green"])
    probabilities = [{"value": color, "probability": p} for color, p in entries]
    row = {"name": "color", "choice": "blue", "probabilities": probabilities}
    with pytest.raises(ValueError, match="Invalid choice probabilities"):
        answers([q], [row], "fixture", 0.0)


def test_choice_accepts_unique_probabilities_in_either_format():
    q = Question("color", "choice", "Which color?", options=["blue", "green"])
    expected = {"green": 0.2, "blue": 0.8}
    entries = [{"value": color, "probability": p} for color, p in expected.items()]
    for probabilities in (entries, expected):
        row = {"name": "color", "choice": "blue", "probabilities": probabilities}
        (answer,) = answers([q], [row], "fixture", 0.0)
        assert answer.choice == "blue"
        assert answer.probabilities == expected


def test_answers_keeps_a_valid_answer():
    (answer,) = answers([Q], [{"name": "done", "type": "predicate", "probability": 0.25}], "fixture", 0.0)
    assert answer.probability == 0.25
