"""A completion check can finish after a stop or after the user takes over."""

import asyncio

import pytest

from freefall.decide.fake import FakeDecider

from test_brain import make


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
