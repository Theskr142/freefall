"""A completion check can finish after a stop or after the user takes over."""

import asyncio

import pytest

from freefall.decide.fake import FakeDecider
from freefall.elements import ElementStore

from test_brain import make
from test_elements import FIELD, table


async def during_check(early, score, stop):
    checking, resume = asyncio.Event(), asyncio.Event()

    class Delayed(FakeDecider):
        async def decide(self, questions, **kwargs):
            if questions[0].name == "step_done" and not checking.is_set():
                checking.set()
                await resume.wait()
                if score is None:
                    return []
            return await super().decide(questions, **kwargs)

    scripts = ["click 10 10\n", 'click 20 20\ndone "old"\n'] if early else ['click 10 10\ndone "old"\n']
    scripts.append('say "Recheck?"\n')
    brain, provider, backend, _ = make(
        scripts,
        decider=Delayed({"risk": 0, "step_done": score}),
        dry_run=False,
        max_turns=2,
        app_response_timeout_s=0.01,
    )
    provider.chunk = 1024
    job = asyncio.create_task(brain.run("open a window"))
    await asyncio.wait_for(checking.wait(), 2)
    if stop:
        brain.killswitch.on_escape(1.0)
        brain.killswitch.on_escape(1.2)
    else:
        brain.interrupt()
    resume.set()
    result = await asyncio.wait_for(job, 3)
    assert [e.kind for e in backend.posted] == ["mouse_move", "mouse_down", "mouse_up"]
    assert result.verified_p is None
    return result, provider


@pytest.mark.parametrize("early", [False, True])
@pytest.mark.parametrize("score", [0.98, 0.1, None])
def test_double_escape_wins_over_a_pending_verdict(early, score):
    result, _ = asyncio.run(during_check(early, score, stop=True))
    assert result.status == "stopped" and result.summary == "Esc pressed twice"


@pytest.mark.parametrize("early", [False, True])
@pytest.mark.parametrize("score", [0.98, 0.1, None])
def test_takeover_discards_the_verdict_and_rechecks_the_screen(early, score):
    result, provider = asyncio.run(during_check(early, score, stop=False))
    assert result.status == "asked" and result.summary == "Recheck?"
    assert "The user interrupted" in provider.calls[-1]["messages"][1].content


def test_stop_while_the_planner_stream_closes_overrides_early_success():
    async def run():
        streaming = asyncio.Event()

        class WaitForStream(FakeDecider):
            async def decide(self, questions, **kwargs):
                if questions[0].name == "step_done":
                    await streaming.wait()
                return await super().decide(questions, **kwargs)

        brain, provider, backend, _ = make(
            ["click 10 10\n", "click 20 20\n"],
            decider=WaitForStream({"risk": 0, "step_done": 0.99}),
            dry_run=False,
            app_response_timeout_s=0.01,
        )
        stream = provider.stream

        async def delayed(*args, **kwargs):
            async for chunk in stream(*args, **kwargs):
                yield chunk
            if len(provider.calls) == 2:
                streaming.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    brain.killswitch.trigger("stop during close")

        provider.stream = delayed
        result = await asyncio.wait_for(brain.run("open a window"), 3)
        assert result.status == "stopped" and result.summary == "stop during close"
        assert result.verified_p is None
        assert [e.kind for e in backend.posted].count("mouse_down") == 1

    asyncio.run(run())


@pytest.mark.parametrize("takeover", [False, True])
@pytest.mark.parametrize("line", ["press space", 'type "a b"'])
@pytest.mark.parametrize("dropped", [False, True])
def test_after_a_takeover_a_key_is_not_checked_against_the_field_planned_before(dropped, line, takeover):
    """`dropped`: the click on the field is in a turn abandoned for the takeover, so it never ran."""

    async def run():
        checking, resume = asyncio.Event(), asyncio.Event()

        class Delayed(FakeDecider):
            async def decide(self, questions, **kwargs):
                if questions[0].name == "step_done" and not checking.is_set():
                    checking.set()
                    await resume.wait()
                return await super().decide(questions, **kwargs)

        click = "click 40 18\n"  # inside FIELD
        brain, _, backend, _ = make(
            [*(["click 600 400\n", click] if dropped else [click]), f"{line}\n", 'say "ok?"\n'],
            decider=Delayed({"risk": 0, "step_done": 0.1}),
            dry_run=False,
            max_turns=4,
            app_response_timeout_s=0.01,
        )
        brain.provider.chunk = 1024
        frame = brain.ring.newest()
        brain.elements = ElementStore()
        brain.elements.put(table(FIELD, seq=frame.seq, size=(frame.width, frame.height)))
        asked = []

        async def confirm(cmd, verdict):
            asked.append(cmd.raw)
            return True

        brain.gate.live, brain.gate.confirm = True, confirm
        if not dropped:
            # The click ran. The takeover comes before the next turn is planned.
            settle = brain._settle

            async def taken_over():
                if takeover and not checking.is_set():
                    brain.interrupt("user mouse_down")
                return await settle()

            brain._settle = taken_over
            resume.set()
        job = asyncio.create_task(brain.run("search"))
        if dropped:
            await asyncio.wait_for(checking.wait(), 2)
            for _ in range(20):  # the turn's click is planned and waits for the verdict
                await asyncio.sleep(0)
            if takeover:
                brain.interrupt("user mouse_down")
            resume.set()
        result = await asyncio.wait_for(job, 5)
        assert result.status == "asked"
        assert [e.kind for e in backend.posted].count("mouse_down") == (2 if dropped and not takeover else 1)
        assert asked == ([line] if takeover else [])

    asyncio.run(run())
