"""The safety checker can be another company's model than the planner. When its
key is refused or its limit is used up, the task's steps run (the offline check
stands in), and at the end nothing says whether it is done. The person read
"model said done but step_done returned no verdict" after every task, with a
planner that works. Now it says which key or limit it is. Offline: made-up replies.
"""

import asyncio

import httpx
import pytest

from freefall.decide.base import MalformedDecision
from freefall.decide.openai_decisions import OpenAIDecisions
from freefall.providers import _http
from freefall.providers.base import ProviderError
from freefall.server.session import failure_message
from test_brain import _clicks, _live
from test_unchecked_ending import ANSWER, REMARK, ask

SCRIPT = ["click 746 519\n", 'done "opened"\n']


def ends(decider):
    brain, _, backend, _ = _live(SCRIPT, decider=decider, early_done_threshold=None)
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "unverified" and result.summary == "opened" and _clicks(backend) == 1
    return failure_message(result)


def openai(monkeypatch, handler):
    base = "https://checker.example.com/v1"

    class Checker(OpenAIDecisions):
        async def decide(self, *a, **k):
            c = httpx.AsyncClient(transport=httpx.MockTransport(handler))
            monkeypatch.setitem(_http._clients, base, (asyncio.get_running_loop(), c))
            return await super().decide(*a, **k)

    return Checker(api_key="made-up", base_url=base)


@pytest.mark.parametrize(
    "status, code, says",
    [
        (401, "invalid_api_key", "refused its key. Check that key or choose another checker."),
        (403, "country", "refused its key. Check that key or choose another checker."),
        (429, "insufficient_quota", "has no credit left. Add credit on its website or choose another checker."),
        (429, "rate_limit_exceeded", "is over its limit. Wait a minute or choose another checker."),
        (500, "server_error", "gave no usable answer. Try again or choose another checker."),
    ],
)
def test_the_end_of_the_task_names_the_checker_and_what_to_do(monkeypatch, status, code, says):
    def refuse(request):
        return httpx.Response(status, json={"error": {"message": "no", "code": code}})

    message = ends(openai(monkeypatch, refuse))
    assert message == f"Task ended without verification: the safety checker openai:gpt-6-luna {says}"


def test_a_checker_that_cannot_be_reached_or_does_not_answer(monkeypatch):
    def down(request):
        raise httpx.ConnectError("refused")

    def slow(request):
        raise httpx.ReadTimeout("slow")

    assert "could not be reached. Check your connection" in ends(openai(monkeypatch, down))
    assert "did not answer in time." in ends(openai(monkeypatch, slow))


class Broken:
    name = "gemini-decision"

    def __init__(self, exc):
        self.exc = exc

    async def decide(self, questions, **_):
        if self.exc:
            raise self.exc
        return []


def test_other_checkers():
    assert "gemini-decision is over its limit." in ends(Broken(MalformedDecision("Gemini Decisions answered HTTP 429")))
    assert "gemini-decision gave no usable answer." in ends(Broken(MalformedDecision("sent no usable answers")))
    # OpenRouter and the other planners' services: the reason is in the text.
    assert "has no credit left." in ends(Broken(ProviderError("429 insufficient_quota", status=429)))
    # It answered, without a verdict: as before.
    assert ends(Broken(None)).endswith("model said done but step_done returned no verdict")


REFUSED = "the safety checker gemini-decision refused its key. Check that key or choose another checker."


@pytest.mark.parametrize(
    ("line", "answer", "note"),
    [
        ("press tab", ANSWER, f"The shirt costs 42 euros. (I couldn't check this on the screen: {REFUSED})"),
        ("press tab", "done\n", f"Finished, but I couldn't check it on the screen: {REFUSED}"),
        ("scroll 0 -300", ANSWER, "The shirt costs 42 euros."),
    ],
)
def test_the_person_reads_it_in_the_app(monkeypatch, line, answer, note):
    broken = Broken(MalformedDecision("Gemini Decisions answered HTTP 401"))
    monkeypatch.setattr("freefall.server.session.get_decider", lambda *_: broken)
    state, said, errors, outcome, *_ = ask(monkeypatch, "fake", line + "\n", answer)
    assert (state, errors, outcome, said) == ("done", [], "unverified", note)


def test_control_the_offline_checker_has_no_reason_to_give(monkeypatch):
    assert ask(monkeypatch, "local", "press tab\n", ANSWER)[1] == "The shirt costs 42 euros." + REMARK
