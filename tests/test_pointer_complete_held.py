"""Pointer lane: a held press when Dexter marks a step complete.

A held press is sent only when it comes up, as one drag (or a click). The
rows of a step marked complete were never read, so a drag that Dexter let go
of in that step was lost, and one it never let go of was lost too, while the
run still ended done. The rows are valid on the wire; how often the model
sends them is not known.
"""

import asyncio

from freefall.point.dexter import DexterPointer
from test_pointer import dexter, masked_jpeg, ring_with
from test_pointer_press_steps import at, presses, step

HOLD = step(0.3, left=(0, 1, 1, 1))  # goes down at 0.3 and stays down
HELD = step(0.6, left=(1, 1, 1, 1))  # still down, moved to 0.6


def run(script):
    lines = []

    async def dispatch(line):
        lines.append(line)
        return True

    async def go():
        async with dexter(script) as (_fake, connect):
            p = DexterPointer("ws://127.0.0.1:8770/ws", max_seconds=5, connect=connect)
            return await p.point("Drag it", frames=ring_with(masked_jpeg()), dispatch=dispatch)

    return asyncio.run(go()), lines


def test_a_drag_let_go_of_in_the_completing_step_is_sent():
    result, lines = run([(HOLD, None), (HELD, None), (step(0.6, left=(1, 0, 0, 0)), "complete")])
    assert presses(lines) == [f"drag {at(0.3)} {at(0.6)}"]
    assert result.status == "done"


def test_a_short_press_let_go_of_in_the_completing_step_is_a_click():
    result, lines = run([(HOLD, None), (step(0.3, left=(1, 0, 0, 0)), "complete")])
    assert presses(lines) == [f"click {at(0.3)}"]
    assert result.status == "done"


def test_a_drag_still_held_at_complete_is_not_done():
    result, lines = run([(HOLD, None), (HELD, "complete")])
    assert presses(lines) == []  # the button never went down in the app
    assert result.status == "error"
    assert "drag was not sent" in result.detail


def test_lines_sent_before_a_drag_left_held_still_go_out():
    click = step(0.2, left=(1, 0, 0, 0))
    result, lines = run([(click, None), (HOLD, None), (HELD, "complete")])
    assert presses(lines) == [f"click {at(0.2)}"]
    assert result.status == "error"


# Controls: the same on #2013's head.


def test_control_a_drag_let_go_of_before_the_completing_step():
    script = [(HOLD, None), (step(0.6, left=(1, 0, 0, 0)), None), (step(0.6), "complete")]
    result, lines = run(script)
    assert presses(lines) == [f"drag {at(0.3)} {at(0.6)}"]
    assert result.status == "done"


def test_control_impossible_while_held_sends_nothing():
    result, lines = run([(HOLD, None), (step(0.6, left=(1, 0, 0, 0)), "impossible")])
    assert presses(lines) == []
    assert result.status == "impossible"


def test_control_a_completing_step_with_nothing_held_is_not_read():
    result, lines = run([(step(0.3), None), (step(0.6, left=(1, 0, 0, 0)), "complete")])
    assert presses(lines) == []
    assert result.status == "done"
