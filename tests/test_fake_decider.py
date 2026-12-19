"""A scripted choice must still exist in the current question."""

import asyncio

import pytest

from freefall.act.ax import AXElement
from freefall.decide.base import target
from freefall.decide.fake import FakeDecider
from test_brain import make


def test_scripted_choice_is_checked_against_each_set_of_options():
    decider = FakeDecider({"target": "Save"})
    (answer,) = asyncio.run(decider.decide([target(["Open", "Save"])]))
    assert answer.choice == "Save"

    with pytest.raises(ValueError, match="Unknown choice"):
        asyncio.run(decider.decide([target(["Open", "Save as"])]))


def test_unscripted_choice_still_uses_the_first_option():
    (answer,) = asyncio.run(FakeDecider().decide([target(["Open", "Save"])]))
    assert answer.choice == "Open"


def test_stale_choice_leaves_grounding_without_a_hint():
    decider = FakeDecider({"target": AXElement("AXButton", "Save").label()})
    brain, _, _, _ = make('done "ok"\n', decider=decider)
    brain.cursor = lambda: (50, 30)
    brain.ax_chain = lambda x, y: [AXElement("AXButton", "Open"), AXElement("AXWindow", "Editor")]

    asyncio.run(brain.ground_target("What does this do?", brain.ring.newest()))

    assert decider.calls[0]["questions"] == ["target"]
    assert not brain.hints
