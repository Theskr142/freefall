"""A task that ends early after a step ran says so: "try again" alone could
order the same thing twice, and in Background the app may not be in view. The
next request hears which steps ran, never the text they typed. No model, app
or real input."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall.brain import RunResult
from freefall.config import Config
from freefall.server.session import Session
from freefall.types import Frame

SAID = "Some steps already ran, so check the app before you ask again."
CLICK = ("click", "click 340 330")


def finish(end, ran=(), mode="background", before=(), unanswered=()):
    """What the user reads and what the next request hears when a task ends with `end`."""

    async def run():
        s = Session(Config(max_seconds=0.2))
        s.emit, s.mode, s.memory = AsyncMock(), mode, "Recent tasks: none"
        s.acted.extend((s.clock.now() - 5, *line) for line in before)
        task = s.tasks.add("add one ticket", activate=True)
        s.current = task.id

        async def fake_run(_):
            s.acted.extend((s.clock.now(), *line) for line in ran)
            s.unanswered.extend((s.clock.now(), *line) for line in unanswered)
            if end == "time limit":
                await asyncio.sleep(30)
            return end

        try:
            brain = SimpleNamespace(run=fake_run, cfg=SimpleNamespace(guide=mode == "guide"), said=[])
            await s.plan(brain, task)
            said = [c.kwargs["message"] for c in s.emit.await_args_list if c.args == ("error",)]
            notes = s.tasks.notes(task.id)
            return said, [row[1] for row in s.history], notes
        finally:
            await s.close()

    return asyncio.run(run())


LOST = RunResult("error", error="ConnectError: getaddrinfo failed")
ENDS = {
    "connection lost": (LOST, "Task failed: ConnectError: getaddrinfo failed"),
    "turn limit": (RunResult("max_turns", turns=6), "Stopped after 6 turns without finishing"),
    "time limit": ("time limit", "Task exceeded its time limit"),
    "the brain's own time limit": (RunResult("timeout"), "Task exceeded its time limit"),
}


@pytest.mark.parametrize("name", ENDS)
def test_the_user_and_the_next_request_hear_that_steps_ran(name):
    end, message = ENDS[name]
    said, history, notes = finish(end, [CLICK])
    assert said == [f"{message}. {SAID}"] and notes == said
    assert len(history) == 1 and history[0].startswith("these steps ran before it ended: click 340 330. not finished (")


@pytest.mark.parametrize("name", ENDS)
def test_a_step_without_an_answer_may_have_run(name):
    end, message = ENDS[name]
    said, history, _ = finish(end, unanswered=[CLICK])
    assert said == [f"{message}. A step may already have run, so check the app before you ask again."]
    assert history[0].startswith("these steps ran before it ended: click 340 330 (may have run). not finished (")
    assert finish(end, [("press", "press return")], unanswered=[CLICK])[0] == [f"{message}. {SAID}"]


@pytest.mark.parametrize("name", ENDS)
def test_nothing_is_added_when_nothing_ran(name):
    end, message = ENDS[name]
    said, history, _ = finish(end)
    assert said == [message]
    assert len(history) == 1 and history[0].startswith("not finished (")


@pytest.mark.parametrize("line", [("scroll", "scroll 10 10 0 300"), ("open", 'open "Mail"'), ("el_focus", "focus #2")])
def test_a_step_that_is_safe_twice_is_not_mentioned(line):
    assert finish(LOST, [line])[0] == [ENDS["connection lost"][1]]


def test_steps_of_an_earlier_task_do_not_count():
    assert finish(LOST, before=[CLICK])[0] == [ENDS["connection lost"][1]]


def test_dry_run_did_nothing():
    assert finish(LOST, [CLICK], mode="dry-run")[0] == [ENDS["connection lost"][1]]


def test_the_typed_text_is_left_out():
    ran = [CLICK, ("type", 'type "my private words"'), ("el_type", 'type #4 "more of them"'), ("press", "press return")]
    _, history, _ = finish(LOST, ran)
    assert "click 340 330; type ...; type ...; press return. " in history[0]
    assert "private" not in history[0] and "more of them" not in history[0]


def test_a_task_the_user_stopped_does_not_say_it():
    said, _, _ = finish(RunResult("stopped", summary="stopped"), [CLICK])
    assert said == ["Task stopped"]


def test_a_finished_task_does_not_say_it():
    said, history, notes = finish(RunResult("done", summary="one ticket is in the basket"), [CLICK])
    assert said == [] and history == notes == ["one ticket is in the basket"]


def test_a_long_reason_keeps_the_sentence():
    said, _, _ = finish(RunResult("error", error="x" * 900), [CLICK])
    assert len(said[0]) == 300 and said[0].endswith(SAID)


@pytest.mark.parametrize(
    "reply,steps",
    [
        ({"ok": True}, ["click 30 20"]),
        ({"ok": False, "error": "refused"}, []),
        (None, ["click 30 20 (may have run)"]),
        ("cut off", ["click 30 20 (may have run)"]),
    ],
)
def test_the_apps_answer_decides_what_counts(reply, steps):
    async def run():
        s = Session(Config(provider="fake", decider="fake"), ws=object())
        s.emit = AsyncMock()
        s.ring.push(Frame(b"\xff\xd8jpeg", 64, 40, s.clock.now()))
        sent = asyncio.Event()

        async def request(*args, **kwargs):
            sent.set()
            if reply == "cut off":  # the task's time limit ends the wait
                await asyncio.sleep(30)
            return reply

        s.request = request
        try:
            act = asyncio.create_task(s.call("act", lines=["click 30 20"]))
            await sent.wait()
            if reply == "cut off":
                act.cancel()
            await asyncio.gather(act, return_exceptions=True)
            s.mode = "background"  # sent in Dry-run above, which asks nothing but reports no steps
            return s.steps_since(0)
        finally:
            await s.close()

    assert asyncio.run(run()) == steps
