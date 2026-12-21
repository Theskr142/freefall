"""A declined confirmation for an `open` step never reaches the executor.

test_brain covers a declined `type`. Opening an app goes through the same
gate but not through the input backend (the app client opens it), so a
regression there would not show up as posted input events. These tests count
the commands the executor is given: declined, the `open` is never run and the
task stops; accepted, it runs once. Offline: fake model, fake decider, dry-run
input backend.
"""

import asyncio

import pytest

from freefall.decide.fake import FakeDecider
from test_brain import make


def run_open(answer):
    brain, _, backend, _ = make(
        ['open "Calculator"\ndone "opened"\n'], decider=FakeDecider({"risk": 4, "step_done": 0.9})
    )
    brain.cfg.dry_run = False
    brain.gate.live = True
    asked, ran = [], []

    async def confirm(cmd, verdict):
        asked.append(cmd.verb)
        return answer

    brain.gate.confirm = confirm
    execute = brain.executor.execute

    async def recording(cmd, frame):
        ran.append(cmd.verb)
        return await execute(cmd, frame)

    brain.executor.execute = recording
    result = asyncio.run(brain.run("open the calculator"))
    return result, asked, ran, backend


@pytest.mark.parametrize("answer", [False, True], ids=["declined", "accepted"])
def test_the_open_step_runs_only_when_confirmed(answer):
    result, asked, ran, backend = run_open(answer)
    assert asked == ["open"]
    assert ran.count("open") == (1 if answer else 0)
    assert backend.posted == []
    verdict = result.timings[0].extra["verdict"]
    if answer:
        assert verdict == "allow" and result.status == "done"
    else:
        assert verdict == "deny" and result.status != "done"
