"""A scroll or right click can cancel a hold while the left button is still down."""

import pytest

from test_pointer_press_steps import at, lane_lines, point, presses, step

DOWN = (1, 1, 1, 1)


def scroll(left=DOWN):
    rows = step(0.3, left=left)
    rows[0][4] = -1.0
    return rows


def right(left=DOWN):
    return step(0.3, left=left, right=(0, 1, 0, 0))


@pytest.mark.parametrize("cancel,expected", [(scroll, f"scroll {at(0.3)} 0 40"), (right, f"click {at(0.3)} right")])
def test_releasing_a_cancelled_hold_does_not_click(cancel, expected):
    steps = [step(0.3, left=DOWN), cancel(), step(0.3, left=(1, 0, 0, 0))]
    assert lane_lines(steps) == [expected]


def test_a_cancelled_press_stays_cancelled_across_moves_and_other_gestures():
    steps = [step(0.3, left=DOWN), scroll(), right(), step(0.6, left=DOWN), step(0.8)]
    assert lane_lines(steps) == [
        f"scroll {at(0.3)} 0 40",
        f"click {at(0.3)} right",
        f"move {at(0.6)}",
        f"move {at(0.8)}",
    ]


def test_pointer_does_not_click_where_the_cancelled_press_moved():
    assert point([step(0.3, left=DOWN), scroll(), step(0.6, left=DOWN), step(0.6)]) == []


@pytest.mark.parametrize("cancel", [scroll, right])
def test_a_new_press_during_the_cancelling_step_still_counts(cancel):
    steps = [step(0.3, left=DOWN), cancel(left=(1, 0, 1, 1)), step(0.3, left=(1, 0, 0, 0))]
    assert presses(lane_lines(steps)) == ([f"click {at(0.3)} right"] if cancel is right else []) + [f"click {at(0.3)}"]


def test_a_new_drag_after_cancellation_starts_at_the_new_press():
    again = step([0.3, 0.3, 0.5, 0.6], left=(1, 0, 1, 1))
    steps = [step(0.3, left=DOWN), scroll(), again, step(0.8)]
    assert presses(lane_lines(steps)) == [f"drag {at(0.5)} {at(0.8)}"]
