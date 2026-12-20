"""The repeat guard and a retype that changes the screen (#1260, item 4).

A field that appends shows new text after every identical `type`, so a
changed screen is no sign of progress for a turn that types: the same typing
turn three times running stops as stuck. Scrolls and Next clicks that keep
changing the screen stay exempt.
"""

import asyncio

import pytest

from freefall.decide.fake import FakeDecider
from test_brain import _clicks, _live, _screen_moves_after_each_action

# The local decider's step_done has no opinion: a fixed 0.5.
NO_OPINION = FakeDecider({"risk": 0})


def _typed(backend):
    return [e.text for e in backend.posted if e.kind == "unicode"]


@pytest.mark.parametrize("line", ['type "hello"', 'write "hello"'])
def test_retyping_into_a_field_that_appends_stops_as_stuck(line):
    brain, provider, backend, _ = _live(line + "\n", decider=NO_OPINION, max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3 and len(provider.calls) == 3
    assert _typed(backend) == ["hello", "hello"]  # the third copy never ran
    assert "exactly the same actions" in provider.calls[2]["messages"][1].content


def test_a_typing_turn_with_other_lines_is_still_a_typing_turn():
    brain, provider, backend, _ = _live('click 400 300\ntype "hello"\n', decider=NO_OPINION, max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["hello", "hello"]


def test_retyping_with_no_screen_change_is_stuck_as_before():
    brain, provider, backend, _ = _live('type "hello"\n', decider=NO_OPINION, max_turns=6)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["hello", "hello"]


@pytest.mark.parametrize("line", ["scroll 640 400 0 500", "click 900 700"])
def test_scrolls_and_next_clicks_that_change_the_screen_keep_running(line):
    brain, provider, backend, _ = _live(line + "\n", decider=NO_OPINION, max_turns=5)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "max_turns" and result.turns == 5 and len(provider.calls) == 5
    assert _typed(backend) == []
    if line.startswith("click"):
        assert _clicks(backend) == 5


class ReadsTheScreen(FakeDecider):
    """step_done says done once a frame shows the typed text."""

    async def decide(self, questions, *, text="", images=(), state=None):
        shown = any(f.jpeg.startswith(b"\xff\xd8moved") for f in images)
        self.answers = {"risk": 0, "step_done": 0.95 if shown else 0.1}
        return await super().decide(questions, text=text, images=images, state=state)


def test_a_decider_that_reads_the_screen_ends_the_run_after_one_type():
    brain, provider, backend, _ = _live('type "hello"\n', decider=ReadsTheScreen(), max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "done" and result.turns == 1
    assert _typed(backend) == ["hello"]
    assert "verified complete by step_done" in result.summary
