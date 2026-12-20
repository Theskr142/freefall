"""Esc twice while the planner waits for the screen to react to its last action.

After a turn's lines run, the CLI planner waits up to app_response_timeout_s
for a frame that shows the effect (Brain._settle). On a screen that does not
change, that wait used to run out before the kill switch was read: the run
ended seconds after Esc twice, a held key stayed down until then, the model
got a "no visible screen change" note for a run that had already stopped,
and on the last turn the run ended as max_turns (CLI exit 0), not stopped.
Offline: scripted planner, fake decider, synthetic frames, dry-run backend.
"""

import asyncio
import time

from freefall.decide.fake import FakeDecider
from freefall.types import Frame

from test_brain import DISPLAY, make

WAIT_S = 3.0  # the screen wait each run would otherwise use up
QUICK_S = 1.0  # a stop well inside that wait


def _planner(script, step_done=0.1, **cfg):
    brain, provider, backend, decider = make(
        script,
        decider=FakeDecider({"risk": 0, "step_done": step_done}),
        dry_run=False,
        app_response_timeout_s=WAIT_S,
        **{"max_seconds": 30, **cfg},
    )
    provider.chunk = len(script)  # the whole reply at once
    return brain, provider, backend, decider


def _after_click(brain, backend, delay, act):
    """Run `act` `delay` s after the click's button comes up: the turn's lines
    are done and the brain is waiting for the screen."""
    post = backend.post
    stamps = {}

    def posting(ev):
        out = post(ev)
        if ev.kind == "key_up" and "released" not in stamps:
            stamps["released"] = time.perf_counter()
        if ev.kind == "mouse_up" and "act" not in stamps:
            stamps["act"] = None

            def fire():
                stamps["act"] = time.perf_counter()
                act()

            asyncio.get_running_loop().call_later(delay, fire)
        return out

    backend.post = posting
    return stamps


def _esc_while_waiting(brain, backend):
    return _after_click(brain, backend, 0.2, lambda: brain.killswitch.trigger("Esc pressed twice"))


def _no_change_notes(brain):
    return [f for f in brain.feedback if f.startswith("No visible screen change")]


def test_esc_twice_while_the_last_turn_waits_for_the_screen_stops_at_once():
    brain, provider, backend, _ = _planner("hold shift\nclick 10 10\n", max_turns=1)
    stamps = _esc_while_waiting(brain, backend)
    result = asyncio.run(brain.run("select with shift"))
    ended = time.perf_counter()
    assert result.status == "stopped" and result.summary == "Esc pressed twice"  # not max_turns
    assert ended - stamps["act"] < QUICK_S
    assert stamps["released"] - stamps["act"] < QUICK_S  # shift comes up now, not after the wait
    assert not _no_change_notes(brain)


def test_esc_twice_while_a_middle_turn_waits_for_the_screen_plans_no_more():
    brain, provider, backend, _ = _planner("click 10 10\n", max_turns=3)
    stamps = _esc_while_waiting(brain, backend)
    result = asyncio.run(brain.run("open it"))
    assert result.status == "stopped" and time.perf_counter() - stamps["act"] < QUICK_S
    assert len(provider.calls) == 1 and not _no_change_notes(brain)


def test_esc_twice_while_a_done_line_waits_for_the_screen_skips_the_check():
    # 0.6: below the early check (0.8) and at or above done (0.5), so this
    # done waits for the screen and would then be verified.
    brain, provider, backend, decider = _planner('click 10 10\ndone "opened"\n', step_done=0.6, max_turns=3)
    stamps = _esc_while_waiting(brain, backend)
    result = asyncio.run(brain.run("open it"))
    assert result.status == "stopped" and time.perf_counter() - stamps["act"] < QUICK_S
    assert len(provider.calls) == 1
    assert not [c for c in decider.calls if "step_done" in c["questions"]]  # nothing sent to verify it


def test_a_screen_change_during_the_wait_still_ends_it_without_a_stop():
    brain, provider, backend, _ = _planner("click 10 10\n", max_turns=1)
    changed = Frame(b"\xff\xd8changed", 1280, 831, 0.0, display=DISPLAY)

    def push():
        changed.t = brain.clock.now()
        brain.ring.push(changed)

    stamps = _after_click(brain, backend, 0.2, push)
    result = asyncio.run(brain.run("open it"))
    assert result.status == "max_turns" and time.perf_counter() - stamps["act"] < QUICK_S
    assert not brain.killswitch.stopped and not _no_change_notes(brain)


def test_cancelling_the_run_during_the_wait_leaves_no_waiter():
    """The app's Stop cancels the run task. The wait is cancelled with it."""
    brain, provider, backend, _ = _planner("click 10 10\n", max_turns=1)
    stamps = _after_click(brain, backend, 0.2, lambda: None)

    async def go():
        job = asyncio.create_task(brain.run("open it"))
        while stamps.get("act") is None:
            await asyncio.sleep(0.01)
        job.cancel()
        try:
            await job
        except asyncio.CancelledError:
            return True
        return False

    assert asyncio.run(go())
    assert not brain.ring._waiters
