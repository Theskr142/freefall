"""The connection to the model breaks after the first line of a reply has run.

The whole task ended there: "Check your connection or proxy, then try again". Broken off before the first line, the
same turn is planned once more; ended early without an error, the next turn goes on. Now a reply that breaks off after
a line is followed by the next turn too, and nothing is planned or pressed twice.
Offline: a fake planner and recording input, no model, no window, no real input.
"""

import asyncio

import httpx
import pytest

from freefall.decide.fake import FakeDecider
from freefall.providers.base import ProviderError
from test_brain import _clicks, _live
from test_unreadable_reply_retry import Planner, turn_of

REQ = httpx.Request("POST", "https://api.example.com/v1/chat")
BREAKS = {
    "dropped": httpx.RemoteProtocolError("peer closed connection without sending complete message body", request=REQ),
    "reset": httpx.ReadError("connection reset", request=REQ),
    "silent": httpx.ReadTimeout("timed out", request=REQ),
    "busy": ProviderError("HTTP 503 from api.example.com: overloaded", status=503),
    "limit": ProviderError("HTTP 429 from api.example.com: too many requests", status=429),
}


class Slow(Planner):
    """The next part of a reply comes when the line before it has run, as with a real model."""

    async def stream(self, messages, **kw):
        async for part in super().stream(messages, **kw):
            yield part
            for _ in range(20):
                await asyncio.sleep(0)
            await asyncio.sleep(0.02)


def run(*replies, max_turns=5, **cfg):
    brain, _, backend, _ = _live(
        "", decider=FakeDecider({"risk": 0, "step_done": 0.99}), max_turns=max_turns, early_done_threshold=None, **cfg
    )
    brain.provider = Slow(*replies)
    waits = []

    async def no_wait(s):
        waits.append(s)

    brain._blip_sleep = no_wait
    result = asyncio.run(brain.run("open the report"))
    return result, brain.provider, backend, waits


def told(call):
    return call["messages"][1].content


@pytest.mark.parametrize("how", BREAKS)
def test_the_task_goes_on_after_a_break_in_the_middle_of_a_reply(how):
    result, provider, backend, waits = run(["click 100 200\n", BREAKS[how]], "click 300 400\n", 'done "opened"\n')
    assert result.status == "done", result.error
    assert _clicks(backend) == 2, "the line before the break ran once and is not run again"
    assert [turn_of(c) for c in provider.calls] == ["Turn 1 of 5", "Turn 2 of 5", "Turn 3 of 5"]
    assert waits == []
    assert "broke in the middle of your last reply" in told(provider.calls[1])
    assert "click 100 200" in told(provider.calls[1]), "the model is told what ran"


def test_half_a_line_at_the_break_never_runs():
    result, provider, backend, _ = run(["click 100 200\n", "click 640 3", BREAKS["dropped"]], 'done "opened"\n')
    assert result.status == "done", result.error
    assert _clicks(backend) == 1


def test_a_done_that_arrived_before_the_break_counts():
    result, provider, _, _ = run(['done "opened"\n', BREAKS["dropped"]], 'done "never asked"\n')
    assert (result.status, result.summary) == ("done", "opened")
    assert len(provider.calls) == 1


def test_a_say_line_before_the_break_is_not_taken_for_a_question():
    result, provider, backend, _ = run(
        ['say "I open the report."\n', BREAKS["dropped"]], "click 100 200\n", 'done "opened"\n'
    )
    assert result.status == "done", result.error
    assert _clicks(backend) == 1


# Controls: right before the change too, and they must stay so.


def test_control_two_breaks_in_a_row_end_the_task_with_the_advice():
    result, provider, backend, _ = run(
        ["click 100 200\n", BREAKS["dropped"]], ["click 300 400\n", BREAKS["dropped"]], 'done "never"\n'
    )
    assert result.status == "error" and result.error.startswith("Check your connection or proxy")
    assert len(provider.calls) <= 2


def test_control_a_refused_key_in_the_middle_of_a_reply_still_ends_the_task():
    refused = ProviderError("HTTP 401 from api.example.com: invalid key", status=401)
    result, provider, _, waits = run(["click 100 200\n", refused], 'done "never"\n')
    assert result.status == "error" and result.error.startswith("Re-enter the key")
    assert len(provider.calls) == 1 and waits == []


def test_control_a_break_before_the_first_line_is_planned_once_more():
    result, provider, backend, waits = run(BREAKS["dropped"], "click 100 200\n", 'done "opened"\n')
    assert result.status == "done" and waits == [1.0]
    assert [turn_of(c) for c in provider.calls] == ["Turn 1 of 5", "Turn 1 of 5", "Turn 2 of 5"]


def test_control_a_reply_that_just_ends_early_goes_on():
    result, provider, backend, _ = run("click 100 200\n", "click 300 400\n", 'done "opened"\n')
    assert result.status == "done" and _clicks(backend) == 2


def test_a_stop_at_the_break_stays_a_stop():
    brain, _, backend, _ = _live("", decider=FakeDecider({"risk": 0, "step_done": 0.99}), early_done_threshold=None)

    class StopThenBreak(Planner):
        async def stream(self, messages, **kw):
            self.calls.append({"messages": messages, "images": 0})
            yield "click 100 200\n"
            await asyncio.sleep(0.02)
            brain.killswitch.trigger("user")
            raise BREAKS["dropped"]

    brain.provider = StopThenBreak()
    result = asyncio.run(brain.run("open the report"))
    assert result.status == "stopped" and len(brain.provider.calls) == 1
