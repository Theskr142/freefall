"""Pointer lane: a double click whose second press is still down when its step
ends is one double click.

The next step starts with the button still down. It was read as a new press,
so the lane sent a third click after the double click, at the same spot. The
rows are valid on the wire; how often the model sends them is not known.
"""

from freefall.point.gestures import classify
from test_pointer_press_steps import at, lane_lines, point, presses, step

HELD_DOUBLE = step(0.3, left=(1, 0, 1, 1))  # second press still down at the end


def test_a_held_double_click_is_not_followed_by_a_third_click():
    assert presses(lane_lines([HELD_DOUBLE, step(0.3, left=(1, 0, 0, 0))])) == [f"double {at(0.3)}"]


def test_a_double_click_held_over_several_steps_is_one_double_click():
    steps = [HELD_DOUBLE, step(0.3, left=(1, 1, 1, 1)), step(0.3, left=(1, 1, 0, 0))]
    assert presses(lane_lines(steps)) == [f"double {at(0.3)}"]


def test_moving_while_the_double_click_is_held_is_not_a_drag():
    sent = lane_lines([HELD_DOUBLE, step(0.6, left=(1, 1, 1, 1)), step(0.6, left=(0, 0, 0, 0))])
    assert presses(sent) == [f"double {at(0.3)}"]
    assert f"move {at(0.6)}" in sent


def test_a_scroll_while_the_double_click_is_held_is_not_a_third_click():
    scrolled = step(0.3, left=(1, 1, 1, 1))
    scrolled[0][4] = -1.0
    sent = lane_lines([HELD_DOUBLE, scrolled, step(0.3, left=(1, 0, 0, 0))])
    assert presses(sent) == [f"double {at(0.3)}"]


def test_a_new_click_after_the_held_double_click_comes_up_is_a_click():
    sent = lane_lines([HELD_DOUBLE, step([0.3, 0.3, 0.6, 0.6], left=(1, 0, 1, 0))])
    assert presses(sent) == [f"double {at(0.3)}", f"click {at(0.6)}"]


def test_a_new_hold_after_the_held_double_click_starts_where_it_went_down():
    steps = [HELD_DOUBLE, step([0.3, 0.3, 0.5, 0.5], left=(1, 0, 1, 1)), step(0.8, left=(1, 0, 0, 0))]
    assert presses(lane_lines(steps)) == [f"double {at(0.3)}", f"drag {at(0.5)} {at(0.8)}"]


def test_the_classifier_reads_the_held_double_click_as_no_new_press():
    assert classify(step(0.3, left=(1, 0, 0, 0)), held=False, double_held=True).kind == "move"
    assert classify(step(0.3, left=(1, 0, 0, 0)), held=False).kind == "click"  # without it: a new press


def test_the_pointer_sends_one_double_click_end_to_end():
    assert point([HELD_DOUBLE, step(0.3, left=(1, 0, 0, 0))]) == [f"double {at(0.3)}"]


# Controls: the same on #2013's head.


def test_control_a_double_click_that_ends_up_then_a_press_is_a_click():
    sent = lane_lines([step(0.3, left=(1, 0, 1, 0)), step(0.3, left=(1, 0, 0, 0))])
    assert presses(sent) == [f"double {at(0.3)}", f"click {at(0.3)}"]


def test_control_a_double_click_in_one_step():
    assert presses(lane_lines([step(0.3, left=(1, 0, 1, 0))])) == [f"double {at(0.3)}"]


def test_control_a_press_held_into_the_next_step_is_still_one_click():
    sent = lane_lines([step(0.3, left=(0, 1, 1, 1)), step(0.3, left=(1, 1, 0, 0))])
    assert presses(sent) == [f"click {at(0.3)}"]


def test_a_new_press_inside_a_scroll_step_after_the_double_click_is_a_click():
    # The double click's press comes up and a new one goes down while the step scrolls.
    scrolled = step(0.3, left=(1, 0, 1, 1))
    scrolled[0][4] = -1.0
    sent = lane_lines([HELD_DOUBLE, scrolled, step(0.3, left=(1, 0, 0, 0))])
    assert presses(sent) == [f"double {at(0.3)}", f"click {at(0.3)}"]


def test_a_new_press_inside_a_right_click_step_after_the_double_click_is_a_click():
    righted = step(0.3, left=(1, 0, 1, 1), right=(0, 1, 0, 0))
    sent = lane_lines([HELD_DOUBLE, righted, step(0.3, left=(1, 0, 0, 0))])
    assert presses(sent) == [f"double {at(0.3)}", f"click {at(0.3)} right", f"click {at(0.3)}"]
