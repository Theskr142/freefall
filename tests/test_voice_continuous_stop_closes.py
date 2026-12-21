"""A continuous-voice request the user stopped is not left active.

`freefall run --continuous` keeps every voice request in tasks.sqlite, which
outlives the process, and every later run tells its planner about each task
that is not done. A single `freefall run` closes its request when the user
stops it (Esc twice, Ctrl+C) or when it never started; a continuous request
did not: it stayed active, so the next run listed it as pending work. Now the
same rules hold for each continuous request. A spoken "stop" is the user's
stop too. A request the app stopped itself (capture lost, a time limit, the
session going idle) stays available to `task activate`, as in a single run.

Offline: the real CLI and task store, a stand-in voice session that hands
requests to the CLI, and a stand-in planner. No capture, input, audio or model.
"""

import asyncio
from types import SimpleNamespace

import pytest

from freefall import cli
from freefall.audio import session
from freefall.brain import Brain, RunResult
from freefall.capture import backends, displays
from freefall.capture.capturer import Capturer
from freefall.config import Config
from freefall.tasks import TaskStore
from freefall.types import DisplayGeometry

ESC = "Esc pressed twice"


def run_cli(monkeypatch, tmp_path, plan, end):
    """One continuous session with one request. `plan(brain)` stands in for
    the planner; `end(switch, job)` is what the voice session does while the
    request runs. Returns the request's status in the store."""
    started = asyncio.Event()

    async def queue(args, cfg, decider, switch, run_request, out, **kwargs):
        job = asyncio.create_task(run_request("open the calendar"))
        await started.wait()
        await end(switch, job)
        await asyncio.gather(job, return_exceptions=True)
        return 1

    async def run(brain, text):
        started.set()
        return await plan(brain)

    monkeypatch.setattr(displays, "pick_display", lambda _: DisplayGeometry(1, 0, 0, 640, 480, 1, True))
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="fixture"))
    monkeypatch.setattr(Capturer, "start", lambda c: c)
    monkeypatch.setattr(session, "run_continuous", queue)
    monkeypatch.setattr(Brain, "run", run)
    args = cli.build_parser().parse_args(["run", "--continuous", "--voice-file", "fixture.wav", "--no-tap"])
    cfg = Config(provider="fake:demo", decider="local", data_dir=str(tmp_path), runs_dir=str(tmp_path))
    asyncio.run(asyncio.wait_for(cli._run_async(args, cfg), 5))
    store = TaskStore(tmp_path / "tasks.sqlite")
    try:
        (task,) = store.list()
        return task.status
    finally:
        store.close()


async def stalled(brain):
    await asyncio.Future()  # a planner that never answers


def stops_with(reason):
    """The planner ends as stopped once the switch is tripped for `reason`."""

    async def plan(brain):
        while not brain.killswitch.stopped:
            await asyncio.sleep(0.01)
        return RunResult("stopped", summary=brain.killswitch.reason, turns=1)

    async def end(switch, job):
        switch.trigger(reason)

    return plan, end


def cancels_with(reason):
    """The voice session trips the switch for `reason` and cancels the
    request still planning, as run_continuous does when it ends."""

    async def end(switch, job):
        switch.trigger(reason)
        job.cancel()

    return stalled, end


@pytest.mark.parametrize(
    "case",
    [
        "Esc twice",
        "spoken stop",
        "Ctrl+C while planning",  # run_continuous closes with this reason, then cancels
        "Esc while planning",
        "never started",
    ],
)
def test_a_request_the_user_stopped_or_that_never_started_is_closed(monkeypatch, tmp_path, case):
    if case == "Esc twice":
        plan, end = stops_with(ESC)
    elif case == "spoken stop":
        plan, end = stops_with("spoken stop")
    elif case == "Ctrl+C while planning":
        plan, end = cancels_with("voice session closed")
    elif case == "Esc while planning":
        plan, end = cancels_with(ESC)
    else:

        async def plan(brain):
            return RunResult("error", error="model call failed", turns=1, failed_model="fake")

        async def end(switch, job):
            pass

    assert run_cli(monkeypatch, tmp_path, plan, end) == "done"


@pytest.mark.parametrize(
    "case",
    ["capture lost", "voice task timed out", "session idle while planning", "out of turns"],
)
def test_a_request_the_app_stopped_stays_available(monkeypatch, tmp_path, case):
    if case == "capture lost":
        plan, end = stops_with("screen capture failed")
    elif case == "voice task timed out":
        plan, end = stops_with("voice task timed out")
    elif case == "session idle while planning":
        plan, end = cancels_with("voice session idle")
    else:

        async def plan(brain):
            return RunResult("max_turns", turns=3, commands=2)

        async def end(switch, job):
            pass

    assert run_cli(monkeypatch, tmp_path, plan, end) == "active"


def test_a_finished_request_is_closed(monkeypatch, tmp_path):
    async def plan(brain):
        return RunResult("done", summary="ok", turns=1, commands=1)

    async def end(switch, job):
        pass

    assert run_cli(monkeypatch, tmp_path, plan, end) == "done"
