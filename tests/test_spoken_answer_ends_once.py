"""A question answered with a say line and done is heard once and is no error.

"When is lunch, according to this email?" The model says the answer and writes
done, and the done check then judges a screenshot on which nothing changed. On
a no the model answered again, up to every turn it had.
"""

import asyncio

import pytest

import test_routines as routines
from freefall.decide.fake import FakeDecider
from freefall.providers.fake import FakeProvider
from test_brain import _clicks, _live, make

ANSWER = 'say "Lunch is on Friday at 12."\ndone "answered"\n'
TASK = "When is lunch, according to this email?"


def ask(script, p, **cfg):
    decider = FakeDecider({"risk": 0, "step_done": p})
    brain, provider, backend, _ = _live(script, decider=decider, **{"early_done_threshold": None, **cfg})
    return asyncio.run(brain.run(TASK)), brain, provider, _clicks(backend)


def last_message(provider, call):
    return provider.calls[call]["messages"][1].content


def test_the_answer_is_heard_once_when_the_check_says_no():
    result, brain, provider, _ = ask([ANSWER, 'done "answered"\n'], 0.2)
    assert brain.said == ["Lunch is on Friday at 12."]
    assert result.status == "asked" and result.summary == "Lunch is on Friday at 12." and not result.error
    assert len(provider.calls) == 2
    assert "write done alone and do not say it again" in last_message(provider, 1)


def test_a_model_that_says_it_again_all_the_same_is_stopped_there():
    result, brain, provider, _ = ask(ANSWER, 0.2, max_turns=20)
    assert result.status == "asked" and len(brain.said) == len(provider.calls) == 2


def test_no_verdict_after_an_answer_is_no_error():
    brain, provider, _, _ = make([ANSWER, 'done "answered"\n'], dry_run=False)
    brain.decider = None
    result = asyncio.run(brain.run(TASK))
    assert result.status == "asked" and not result.error
    assert len(brain.said) == 1 and len(provider.calls) == 2


@pytest.mark.parametrize("p", [0.2, None])
def test_an_answer_after_scrolling_through_a_long_mail_is_heard_once(p):
    script = ["scroll 300 300 0 400\n", "scroll 300 300 0 400\n", ANSWER, 'done "answered"\n']
    brain, provider, _, _ = _live(script, decider=FakeDecider({"risk": 0, "step_done": 0.2}), early_done_threshold=None)

    async def verdict(summary):
        return p

    brain._verify_done = verdict
    result = asyncio.run(brain.run(TASK))
    assert result.status == "asked" and len(brain.said) == 1 and len(provider.calls) == 4


def test_an_answer_on_the_last_turn_is_no_error():
    result, brain, _, _ = ask(ANSWER, 0.2, max_turns=1)
    assert result.status == "asked" and not result.error and len(brain.said) == 1


@pytest.mark.parametrize("p", [0.2, None])
def test_a_model_that_only_claims_the_work_is_told_and_then_does_it(p):
    claim = 'say "Opened the report."\ndone "opened"\n'
    brain, provider, backend, _ = _live(
        [claim, "click 100 200\n", 'done "opened"\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.2}),
        max_turns=3,
        early_done_threshold=None,
    )

    async def verdict(summary):
        return p

    brain._verify_done = verdict
    result = asyncio.run(brain.run("Open the report"))
    assert "Otherwise do the task now." in last_message(provider, 1)
    assert _clicks(backend) == 1 and result.status == "unverified"


# ---- controls: these hold today and must keep holding ----


def test_a_check_that_says_yes_ends_the_task_as_done():
    result, brain, provider, _ = ask(ANSWER, 0.9)
    assert result.status == "done" and len(brain.said) == len(provider.calls) == 1


@pytest.mark.parametrize("p", [0.2, None])
def test_an_answer_after_a_click_is_still_checked(p):
    brain, _, backend, _ = _live(
        ["click 100 200\n", ANSWER],
        decider=FakeDecider({"risk": 0, "step_done": 0.2}),
        max_turns=3,
        early_done_threshold=None,
    )

    async def verdict(summary):
        return p

    brain._verify_done = verdict
    result = asyncio.run(brain.run(TASK))
    assert _clicks(backend) == 1 and result.status == "unverified"
    if p is not None:
        assert len(brain.said) == 2  # told as before, no early end


def test_a_routine_that_stopped_half_way_counts_as_work(tmp_path, monkeypatch):
    """The routine typed the name with a brain of its own, then the planner took over."""

    async def go():
        async with routines.app(tmp_path, monkeypatch, mode="background") as c:
            checker = FakeDecider({"risk": 0, "step_done": 0.2})
            monkeypatch.setattr("freefall.server.session.get_decider", lambda *_: checker)
            c.session.decider = checker
            planner = FakeProvider(script=['say "Jev is found."\ndone "found"\n'])
            monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)
            await c.register()
            find = dict(routines.BUTTON, n=5, title="Find")
            c.after = lambda a: a.frame(find)
            await c.receive("input.text.append", text="run weekly report")
            for _ in range(60):
                await asyncio.sleep(0.1)
                if c.session.job.done():
                    break
                c.frame(routines.FIELD, find)
            sent, errors = list(c.lines), c.data("error")
            c.events.clear()
            return sent, errors, planner.calls

    sent, errors, calls = asyncio.run(go())
    assert [line for line in sent if not line.startswith(("say", "done"))] == [sent[0]] and errors
    prompts = ["\n".join(str(m.content) for m in call["messages"]) for call in calls]
    assert "Saved routine: 1 of 2 actions already completed" in prompts[0]
    assert len(prompts) > 1 and not any("do the task now" in text for text in prompts)


@pytest.mark.parametrize("line", ['done "answered"\n', 'say "Opening it"\nwait 10\ndone "opened"\n'])
def test_done_without_words_or_with_more_than_words_is_still_checked(line):
    result, _, provider, _ = ask(line, 0.2, max_turns=3)
    assert result.status == "unverified" and len(provider.calls) == 3
    assert "Check the screen and continue." in last_message(provider, 1)


def test_dry_run_and_a_check_that_is_off_stay_as_they_are():
    decider = FakeDecider({"risk": 0, "step_done": 0.2})
    brain, *_ = make(ANSWER, decider=decider, dry_run=True)
    assert asyncio.run(brain.run(TASK)).status == "unverified"
    brain, *_ = make(ANSWER, dry_run=False, verify_done=False)
    assert asyncio.run(brain.run(TASK)).status == "done"
