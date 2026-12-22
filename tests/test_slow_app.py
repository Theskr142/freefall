"""An app that is only slow must not get the same press twice.

After a click or Return the brain looks for a change for
app_response_timeout_s. An app that answers later used to be reported as an
action that did not work, and a planner that believed it pressed again: two
messages sent, two songs skipped. The next press now waits for a late answer,
and does not run when the screen changed after the picture it was planned on.

Fakes only: scripted planner, pictures pushed by the test, dry-run backend.
"""

import asyncio
import time

import pytest

from freefall.brain import loop
from freefall.types import Frame
from test_brain import DISPLAY, FakeDecider, make

PRESS = "click 300 200\n"


def app(script, answers=None, think=0.0, **cfg):
    """A brain whose app shows its first press `answers` seconds later (None:
    never). The planner takes `think` seconds."""
    brain, provider, backend, _ = make(
        script,
        decider=FakeDecider({"risk": 0, "step_done": 0.9, "needs_replan": 0}),
        dry_run=False,
        early_done_threshold=None,
        **{"max_turns": 5, "app_response_timeout_s": 0.1, **cfg},
    )
    brain.gate.confirmations = False
    run, stream, pressed = brain.executor.execute, provider.stream, []

    def show():
        brain.ring.push(Frame(b"\xff\xd8answered", 1280, 831, brain.clock.now(), display=DISPLAY))

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if cmd.verb in ("click", "press"):
            pressed.append((cmd.raw, time.monotonic()))
            if len(pressed) == 1 and answers is not None:
                asyncio.get_running_loop().call_later(answers, show)
        return res

    async def slow(*a, **kw):
        await asyncio.sleep(think)
        async for chunk in stream(*a, **kw):
            yield chunk

    brain.executor.execute, provider.stream = execute, slow
    return brain, provider, pressed


def told(provider, turn):
    return provider.calls[turn]["messages"][1].content


@pytest.mark.parametrize("think", [0.0, 0.2])
@pytest.mark.parametrize("line", [PRESS, "press return\n"])
def test_a_late_answer_drops_the_second_press(line, think):
    # The app answers after the look for a change ended, while the planner
    # writes or while its press waits.
    brain, provider, pressed = app([line, line, 'done "sent"\n'], answers=0.25, think=think)
    result = asyncio.run(brain.run("send the reply"))
    assert result.status == "done" and [p[0] for p in pressed] == [line.strip()]
    assert "The app may only be slow" in told(provider, 1)
    assert "did not run: the screen changed after your last screenshot" in told(provider, 2)
    assert "The user interrupted" not in told(provider, 2)


def test_return_and_then_the_send_button_is_one_message():
    brain, _, pressed = app(["press return\n", PRESS, 'done "sent"\n'], answers=0.25)
    asyncio.run(brain.run("send the reply"))
    assert [p[0] for p in pressed] == ["press return"]


def test_a_dead_button_is_pressed_again_after_the_wait():
    brain, provider, pressed = app([PRESS, PRESS, PRESS])
    result = asyncio.run(brain.run("send the reply"))
    assert result.status == "stuck" and len(pressed) == 2
    assert pressed[1][1] - pressed[0][1] >= 0.35  # four times the look for a change
    assert "try a different control" in told(provider, 1)


def test_the_planners_own_time_counts_as_waiting():
    brain, _, pressed = app([PRESS, PRESS, 'done "sent"\n'], think=0.6)
    asyncio.run(brain.run("send the reply"))
    assert len(pressed) == 2 and pressed[1][1] - pressed[0][1] < 1.1


def test_a_change_the_planner_saw_does_not_drop_its_press():
    # The answer is in the picture of the second turn: that press is meant.
    brain, provider, pressed = app([PRESS, "wait 300\n", "click 500 400\n", 'done "ok"\n'], answers=0.2)
    asyncio.run(brain.run("next, then finish"))
    assert [p[0] for p in pressed] == ["click 300 200", "click 500 400"]
    assert not any("did not run" in told(provider, i) for i in range(1, len(provider.calls)))


def test_typing_after_a_quiet_click_does_not_wait_and_its_return_runs(monkeypatch):
    # What the typing itself shows on screen must not drop the Return after it.
    monkeypatch.setattr(loop, "SLOW_APP_S", 60.0)
    brain, _, pressed = app([PRESS, 'type "hi"\npress return\n', 'done "ok"\n'])
    run = brain.executor.execute

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if cmd.verb == "type":
            brain.ring.push(Frame(b"\xff\xd8typed", 1280, 831, brain.clock.now(), display=DISPLAY))
        return res

    brain.executor.execute = execute
    start = time.monotonic()
    asyncio.run(brain.run("say hi"))
    assert [p[0] for p in pressed] == ["click 300 200", "press return"]
    assert time.monotonic() - start < 2.0


NOWHERE = "The text may have gone nowhere"


def typed(script, shows, posted=10.0, captured=10.5):
    """A brain whose app shows typed text on screen, or (another window has
    the keyboard) does not. The client says ok both times, says when it typed
    (None: no client) and when it took the next picture (None: none came)."""
    brain, provider, pressed = app(script)
    run, lines = brain.executor.execute, []

    async def execute(cmd, frame):
        res = await run(cmd, frame)
        if cmd.verb == "type":
            lines.append(cmd.raw)
            res.posted_client_t = posted
            if captured is not None:
                f = Frame(b"\xff\xd8typed", 1280, 831, brain.clock.now(), display=DISPLAY, changed=shows)
                f.meta["captured"] = captured
                brain.ring.push(f)
        return res

    brain.executor.execute = execute
    return asyncio.run(brain.run("write eggs on the page")), provider, lines, pressed


def test_text_that_went_nowhere_is_not_called_done():
    result, provider, lines, _ = typed(['type "eggs"\ndone "I wrote it"\n', 'done "it is there"\n'], shows=False)
    assert NOWHERE in told(provider, 1)
    # A field that hides what is typed: done alone is taken, nothing is typed twice.
    assert result.status == "done" and len(provider.calls) == 2 and len(lines) == 1


def test_a_press_after_quiet_typing_does_not_wait(monkeypatch):
    monkeypatch.setattr(loop, "SLOW_APP_S", 60.0)
    start = time.monotonic()
    _, provider, _, pressed = typed(['type "eggs"\n', "press return\n", 'done "ok"\n'], shows=False)
    assert NOWHERE in told(provider, 1) and pressed and time.monotonic() - start < 2.0


@pytest.mark.parametrize(
    "seen",
    [
        {"posted": None},  # no client: a few letters stay under the change gate of the capture
        {"captured": None},  # a slow PC: the next picture is not here yet
        {"captured": 9.5},  # it is here, but from before the typing
    ],
)
def test_nothing_is_said_when_no_picture_can_tell(seen):
    result, provider, lines, _ = typed(['type "eggs"\ndone "I wrote it"\n'], shows=False, **seen)
    assert result.status == "done" and len(provider.calls) == 1 and len(lines) == 1


def test_control_text_that_shows_is_done_at_once():
    result, provider, lines, _ = typed(['type "eggs"\ndone "I wrote it"\n'], shows=True)
    assert result.status == "done" and len(provider.calls) == 1 and len(lines) == 1


@pytest.mark.parametrize("how", ["stop", "takeover"])
def test_a_stop_ends_the_wait(monkeypatch, how):
    monkeypatch.setattr(loop, "SLOW_APP_S", 60.0)
    brain, _, pressed = app([PRESS, PRESS, 'done "ok"\n'])
    monkeypatch.setattr(brain, "_answers_late", lambda frame, presses, wait=brain._answers_late: held(wait, frame))

    waiting = []

    async def held(wait, frame):
        waiting.append(True)
        brain.cfg.app_response_timeout_s = 10.0  # the press waits 40 s from here
        try:
            return await wait(frame, True)
        finally:
            brain.cfg.app_response_timeout_s = 0.1

    async def run():
        task = asyncio.create_task(brain.run("send the reply"))
        while not waiting:
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.3)  # the second press is waiting
        start = time.monotonic()
        brain.killswitch.trigger("esc") if how == "stop" else brain.interrupt("user mouse")
        result = await task
        return result, time.monotonic() - start

    result, took = asyncio.run(run())
    assert took < 5.0 and len(pressed) == 1  # the wait alone would take 40 s
    assert result.status == ("stopped" if how == "stop" else "done")


def test_done_after_a_quiet_press_is_not_called_a_failure():
    brain, provider, pressed = app([PRESS + 'done "sent"\n', 'done "sent"\n'], answers=0.3)
    result = asyncio.run(brain.run("send the reply"))
    assert result.status == "done" and len(pressed) == 1
    assert "did not take effect" not in told(provider, 1) and "may only be slow" in told(provider, 1)
