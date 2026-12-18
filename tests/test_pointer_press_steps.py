"""Pointer lane: a press that spans Dexter steps is one press.

A Dexter step is four rows, and a button can go down after the first row and
stay down into the next step. Each step was read on its own, so one left
press became two clicks (or a click and a drag), one right press over two
steps became two right clicks, and a drag started where its first step ended
instead of where the button went down. The rows are valid on the wire; how
often the model sends them is not known.
"""

import asyncio

import pytest

from freefall.commands import Command, parse_line
from freefall.point.dexter import DexterPointer
from freefall.point.gestures import Lane, classify, to_px
from freefall.point.wire import Rect
from test_pointer import dexter, masked_jpeg, ring_with

CAP = Rect(50, 40, 300, 220)  # test_pointer's FakeDexter capture
Y = 0.3


def at(x):
    return "{} {}".format(*to_px(x, Y, CAP))


def step(xs, left=(0, 0, 0, 0), right=(0, 0, 0, 0)):
    """Four rows at height Y: one x for all of them, or one per row."""
    if not isinstance(xs, (list, tuple)):
        xs = [xs] * 4
    return [[float(xs[i]), Y, float(left[i]), float(right[i]), 0.0] for i in range(4)]


def presses(lines):
    return [line for line in lines if line.split()[0] in ("click", "double", "drag")]


def lane_lines(steps):
    """What the receiver sends for these steps (same calls as DexterPointer)."""
    lane = Lane(CAP, cursor=(200, 150))
    for rows in steps:
        lane.lines(classify(rows, lane.held, right_held=lane.right_held, double_held=lane.double_held))
    return lane.sent


SPANNING = [
    (
        "left from row 1 into the next step",
        [step(0.3, left=(0, 1, 1, 1)), step(0.3, left=(1, 1, 0, 0))],
        [f"click {at(0.3)}"],
    ),
    (
        "left from row 1 over three steps",
        [step(0.3, left=(0, 1, 1, 1)), step(0.3, left=(1, 1, 1, 1)), step(0.3, left=(1, 0, 0, 0))],
        [f"click {at(0.3)}"],
    ),
    (
        "left from row 1, moved while down",
        [step(0.3, left=(0, 1, 1, 1)), step(0.6, left=(1, 1, 1, 1)), step(0.6)],
        [f"drag {at(0.3)} {at(0.6)}"],
    ),
    (
        "right from row 1 into the next step",
        [step(0.5, right=(0, 1, 1, 1)), step(0.5, right=(1, 1, 0, 0))],
        [f"click {at(0.5)} right"],
    ),
    (
        "right down for two whole steps",
        [step(0.5, right=(1, 1, 1, 1)), step(0.5, right=(1, 1, 1, 1)), step(0.5)],
        [f"click {at(0.5)} right"],
    ),
    (
        "drag that moves inside its first step",
        [step([0.2, 0.27, 0.33, 0.4], left=(1, 1, 1, 1)), step(0.6, left=(1, 1, 1, 1)), step(0.6)],
        [f"drag {at(0.2)} {at(0.6)}"],
    ),
    (
        "drag let go at row 1, the step then moves on",
        [step(0.2, left=(1, 1, 1, 1)), step([0.6, 0.7, 0.8, 0.9], left=(1, 0, 0, 0))],
        [f"drag {at(0.2)} {at(0.7)}"],
    ),
]

UNCHANGED = [
    ("double click", [step(0.3, left=(1, 0, 1, 0)), step(0.3)], [f"double {at(0.3)}"]),
    ("short press at row 0", [step(0.3, left=(1, 0, 0, 0)), step(0.3)], [f"click {at(0.3)}"]),
    ("short press at row 2", [step(0.3, left=(0, 0, 1, 0)), step(0.3)], [f"click {at(0.3)}"]),
    (
        "drag still inside each step",
        [step(0.2, left=(1, 1, 1, 1)), step(0.6, left=(1, 1, 1, 1)), step(0.6)],
        [f"drag {at(0.2)} {at(0.6)}"],
    ),
    ("right click at row 0", [step(0.5, right=(1, 0, 0, 0)), step(0.5)], [f"click {at(0.5)} right"]),
    (
        "two separate clicks",
        [step(0.3, left=(1, 0, 0, 0)), step(0.3), step(0.6, left=(1, 0, 0, 0))],
        [f"click {at(0.3)}", f"click {at(0.6)}"],
    ),
    (
        "two separate right clicks",
        [step(0.5, right=(1, 0, 0, 0)), step(0.5, right=(0, 1, 0, 0))],
        [f"click {at(0.5)} right", f"click {at(0.5)} right"],
    ),
]


@pytest.mark.parametrize(
    "steps,expect", [c[1:] for c in SPANNING + UNCHANGED], ids=[c[0] for c in SPANNING + UNCHANGED]
)
def test_each_press_is_one_line(steps, expect):
    assert presses(lane_lines(steps)) == expect


def test_a_hold_starts_where_the_button_went_down():
    g = classify(step([0.1, 0.2, 0.3, 0.4], left=(0, 1, 1, 1)), held=False)
    assert (g.kind, g.at, g.x) == ("hold", (0.2, Y), 0.4)
    g = classify(step([0.5, 0.6, 0.7, 0.8], left=(1, 1, 0, 0)), held=True)
    assert (g.kind, g.x) == ("release", 0.7)
    assert classify(step(0.5, right=(1, 1, 1, 1)), held=False, right_held=True).kind == "move"


def point(steps):
    lines = []

    async def dispatch(line):
        lines.append(line)
        return True

    async def go():
        script = [(s, None) for s in steps] + [(step(steps[-1][-1][0]), "complete")]
        async with dexter(script) as (_fake, connect):
            p = DexterPointer("ws://127.0.0.1:8770/ws", max_seconds=5, connect=connect)
            return await p.point("Do it", frames=ring_with(masked_jpeg()), dispatch=dispatch)

    result = asyncio.run(go())
    assert result.status == "done", result
    for line in lines:
        assert isinstance(parse_line(line, width=400, height=300), Command), line
    return presses(lines)


@pytest.mark.parametrize("case", [SPANNING[0], SPANNING[3], SPANNING[5], *UNCHANGED], ids=lambda c: c[0])
def test_the_pointer_sends_one_press_end_to_end(case):
    _, steps, expect = case
    assert point(steps) == expect


def test_one_spanning_press_leaves_room_for_the_next_click():
    # It used to count as two presses, so the default limit of 2 stopped the
    # click that came after it.
    steps = [step(0.3, left=(0, 1, 1, 1)), step(0.3, left=(1, 1, 1, 1)), step(0.3), step(0.6, left=(1, 0, 0, 0))]
    assert point(steps) == [f"click {at(0.3)}", f"click {at(0.6)}"]
