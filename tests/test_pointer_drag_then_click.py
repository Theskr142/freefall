"""Pointer lane: a click right after a drag, in the step where the drag ends.

The button is down from an earlier step and comes up in this one, then goes
down and comes up again before the step ends. Only the release was read, so
the lane sent the drag and lost the click. With two such presses the step
read as a double click, and the drag was lost instead. The rows are valid on
the wire; how often the model sends them is not known.
"""

from freefall.point.gestures import classify
from test_pointer_press_steps import Y, at, lane_lines, point, presses, step

HOLD = step(0.3, left=(0, 1, 1, 1))  # goes down at 0.3 and stays down


def rows(xs, left):
    """One row per value, at height Y."""
    return [[float(x), Y, float(b), 0.0, 0.0] for x, b in zip(xs, left)]


def test_a_click_after_the_drag_in_the_same_step_is_sent():
    sent = lane_lines([HOLD, step(0.6, left=(1, 0, 1, 0))])
    assert presses(sent) == [f"drag {at(0.3)} {at(0.6)}", f"click {at(0.6)}"]


def test_a_double_click_after_the_drag_does_not_replace_it():
    sent = lane_lines([HOLD, rows([0.6] * 6, (1, 0, 1, 0, 1, 0))])
    assert presses(sent) == [f"drag {at(0.3)} {at(0.6)}", f"double {at(0.6)}"]


def test_the_click_goes_where_it_went_down_after_a_short_press():
    sent = lane_lines([HOLD, step([0.3, 0.3, 0.6, 0.6], left=(1, 0, 1, 0))])
    assert presses(sent) == [f"click {at(0.3)}", f"click {at(0.6)}"]


def test_the_classifier_reports_the_click_with_the_release():
    g = classify(step([0.6, 0.6, 0.7, 0.7], left=(1, 0, 1, 0)), held=True)
    assert (g.kind, g.then) == ("release", ("click", 0.7, Y))
    assert classify(step(0.6, left=(1, 0, 0, 0)), held=True).then is None


def test_the_pointer_sends_both_end_to_end():
    assert point([HOLD, step(0.6, left=(1, 0, 1, 0))]) == [f"drag {at(0.3)} {at(0.6)}", f"click {at(0.6)}"]


# A new press still down when the release step ends is held from where it
# went down (reported on this PR with these two cases).
AGAIN = step([0.6, 0.6, 0.8, 0.8], left=(1, 0, 1, 1))  # lets go at 0.6, down again at 0.8


def test_a_press_still_down_after_the_release_that_comes_up_next_is_a_click():
    sent = lane_lines([HOLD, AGAIN, step(0.8, left=(0, 0, 0, 0))])
    assert presses(sent) == [f"drag {at(0.3)} {at(0.6)}", f"click {at(0.8)}"]


def test_a_press_still_down_after_the_release_drags_from_where_it_went_down():
    sent = lane_lines([HOLD, AGAIN, step(0.9, left=(1, 1, 1, 1)), step(0.95, left=(0, 0, 0, 0))])
    assert presses(sent) == [f"drag {at(0.3)} {at(0.6)}", f"drag {at(0.8)} {at(0.95)}"]


def test_the_classifier_reports_where_the_new_press_went_down():
    g = classify(AGAIN, held=True)
    assert (g.kind, g.at, g.then) == ("release", (0.8, Y), None)
    assert classify(step(0.6, left=(1, 0, 0, 0)), held=True).at is None


# Controls: the same on #2013's head.


def test_control_a_release_alone_is_one_drag():
    sent = lane_lines([HOLD, step(0.6, left=(1, 0, 0, 0))])
    assert presses(sent) == [f"drag {at(0.3)} {at(0.6)}"]


def test_control_a_press_still_down_after_the_release_is_the_next_steps():
    steps = [HOLD, step([0.6, 0.6, 0.8, 0.8], left=(1, 0, 1, 1)), step(0.8, left=(1, 0, 0, 0))]
    assert presses(lane_lines(steps)) == [f"drag {at(0.3)} {at(0.6)}", f"click {at(0.8)}"]


def test_control_a_double_click_without_a_drag():
    assert presses(lane_lines([step(0.3, left=(1, 0, 1, 0))])) == [f"double {at(0.3)}"]


def test_control_a_drag_held_over_several_steps():
    steps = [HOLD, step(0.5, left=(1, 1, 1, 1)), step(0.7, left=(1, 1, 0, 0))]
    assert presses(lane_lines(steps)) == [f"drag {at(0.3)} {at(0.7)}"]
