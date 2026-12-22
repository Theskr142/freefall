"""The app-response clock judges a frame the way the settle wait does.

A client's frame says when it was captured (meta `captured`, the client's
clock), and its acknowledgement says when it posted the input (`at`, same
clock). _settle and screen_moved compare the two; the clock that times the
app's response (_watch_app_response) only compared arrival times. So a frame
captured before the click but arriving after its ack was timed as the click's
response, and a frame that showed the click but beat the ack was missed: the
timing report showed responses that never happened and dropped real ones.

No TCP, model or OS input: a fake planner and a scripted executor.
"""

from __future__ import annotations

import asyncio

from freefall.decide.fake import FakeDecider
from freefall.types import Frame
from test_brain import make

POSTED = 1.5  # when the client posted the click, on its own clock


def run(script, frames, posted):
    """Run `script`. After each click's ack, push the frames `frames` gives
    for that click (its index), as (arrives, captured): `arrives` seconds after
    the ack on the session clock (negative: before it), `captured` on the
    client clock (None: a client whose frame metadata carries no `captured`).
    Each frame's metadata has arrived, as the session marks it. `posted` gives
    each click's post time on the client clock (None: the client sent none).
    Returns the clicks' timings, in order."""
    brain, _, _, _ = make(
        script,
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        dry_run=False,
        app_response_timeout_s=0.05,
        early_done_threshold=None,
        max_turns=3,
    )
    execute = brain.executor.execute
    clicks = 0

    async def scripted(cmd, frame):
        nonlocal clicks
        res = await execute(cmd, frame)
        if cmd.verb == "click":
            ack = brain.clock.now()
            for arrives, captured in frames(clicks):
                meta = {"meta_received": True} if captured is None else {"captured": captured, "meta_received": True}
                brain.ring.push(Frame(b"\xff\xd8moved", 1280, 831, ack + arrives, meta=meta))
            res.posted_client_t, res.posted_t = posted(clicks), ack
            clicks += 1
        return res

    brain.executor.execute = scripted
    result = asyncio.run(brain.run("submit the form"))
    return [t for t in result.timings if t.command.startswith("click")]


def one_click(arrives, captured, posted=POSTED):
    (timing,) = run(
        ['click 746 519\ndone "submitted"\n', 'done "again"\n'],
        lambda _: [(arrives, captured)],
        lambda _: posted,
    )
    return timing


def test_a_frame_captured_before_the_click_is_not_its_response():
    # Arrives after the ack, but was captured (1.4) before the click was
    # posted (1.5): it cannot show the click.
    assert one_click(arrives=0.01, captured=1.4).app_response_t is None


def test_a_frame_that_beat_the_ack_but_shows_the_click_is_its_response():
    timing = one_click(arrives=-0.01, captured=1.6)
    assert timing.app_response_t is not None
    # It arrived before the ack, so the change was on screen when the ack came:
    # the app clock is 0, never negative (clock.py: posted to first change).
    assert timing.clocks()["app_response"] == 0


def test_a_frame_captured_at_the_clicks_own_time_is_its_response():
    # A coarse client clock (Windows) can stamp the change with the post time
    # itself; _settle counts such a frame (_moved_since_mutation), so the clock
    # does too, whether it arrived after the ack or before it.
    assert one_click(arrives=0.01, captured=POSTED).app_response_t is not None
    assert one_click(arrives=-0.01, captured=POSTED).clocks()["app_response"] == 0


def test_a_frame_captured_after_the_click_and_arriving_after_the_ack_is_its_response():
    # Timed from the ack to its arrival, 10 ms later, as before.
    assert round(one_click(arrives=0.01, captured=1.6).clocks()["app_response"]) == 10


def test_each_click_is_timed_against_its_own_post_time():
    # Two clicks posted at 1.5 and 2.5. One frame, captured at 1.8 and
    # arriving after both acks, shows the first click and not the second.
    first, second = run(
        ['click 100 100\nclick 200 200\ndone "both"\n', 'done "again"\n'],
        lambda i: [(0.01, 1.8)] if i == 1 else [],
        lambda i: POSTED + i,
    )
    assert first.app_response_t is not None
    assert second.app_response_t is None


def test_without_captured_meta_arrival_decides_as_before():
    assert one_click(arrives=0.01, captured=None).app_response_t is not None
    assert one_click(arrives=-0.01, captured=None).app_response_t is None


def test_without_a_client_post_time_arrival_decides_as_before():
    assert one_click(arrives=0.01, captured=1.4, posted=None).app_response_t is not None
    assert one_click(arrives=-0.01, captured=1.6, posted=None).app_response_t is None
