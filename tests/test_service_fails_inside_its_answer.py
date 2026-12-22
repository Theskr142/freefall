"""A service says "I failed, try again" inside an answer that began well.

OpenRouter, OpenAI and Anthropic send HTTP 200 before the model has written a word. What goes wrong after that arrives
as an event inside the answer. The step is planned once more, as with the same failure in the HTTP status. The events
are the services' own: the 429 is the example of OpenRouter's page on errors, the others are named in OpenAI's Python
library and on Anthropic's page on errors. Offline: the real model code against a made-up service on 127.0.0.1.
"""

import asyncio
import json

import pytest

from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.providers import get_provider
from test_brain import _clicks, _live
from test_service_asks_to_wait import sse


def openai(code, message):
    return "openai", {"type": "response.failed", "response": {"error": {"code": code, "message": message}}}


def openrouter(code, message):
    choice = {"index": 0, "delta": {"content": ""}, "finish_reason": "error"}
    return "openrouter", {"error": {"code": code, "message": message}, "choices": [choice]}


def anthropic(name):
    return "anthropic", {"type": "error", "error": {"type": name, "message": "made up"}}


PASSING = {
    "openrouter 429": openrouter(429, "Rate limit exceeded"),
    "openrouter 502": openrouter(502, "Provider disconnected unexpectedly"),
    "openai server_error": openai("server_error", "You can retry your request."),
    "openai server_error event": ("openai", {"type": "error", "code": "server_error", "message": "made up"}),
    "openai rate_limit_exceeded": openai("rate_limit_exceeded", "Please try again in 1.2s."),
    "anthropic api_error": anthropic("api_error"),
    "anthropic overloaded_error": anthropic("overloaded_error"),
}
FOR_GOOD = {
    "openrouter 400": openrouter(400, "This endpoint's maximum context length is 200000 tokens"),
    "openrouter 402": openrouter(402, "Insufficient credits"),
    "openai invalid_image": openai("invalid_image", "The image could not be read."),
    "openai insufficient_quota": openai("insufficient_quota", "You exceeded your current quota."),
    "anthropic invalid_request_error": anthropic("invalid_request_error"),
}


class Service:
    """Three steps. The second answer fails `times` times before its first word."""

    def __init__(self, kind, event, times=1):
        self.kind, self.event, self.times = kind, event, times
        self.asked, self.steps = 0, ["click 100 200\n", "click 300 400\n", 'done "opened"\n']

    async def __aenter__(self):
        self.server = await asyncio.start_server(self.one, "127.0.0.1", 0)
        self.url = f"http://127.0.0.1:{self.server.sockets[0].getsockname()[1]}/v1"
        return self

    async def __aexit__(self, *_):
        self.server.close()

    def answer(self):
        if len(self.steps) != 2 or not self.times:
            return sse(self.kind, self.steps.pop(0))
        self.times -= 1
        return f"data: {json.dumps(self.event)}\n\n"

    async def one(self, r, w):
        try:
            while True:
                head = (await r.readuntil(b"\r\n\r\n")).lower()
                await r.readexactly(int(head.split(b"content-length:")[1].split(b"\r\n")[0]))
                self.asked += 1
                data = self.answer().encode()
                head = f"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {len(data)}\r\n\r\n"
                w.write(head.encode() + data)
                await w.drain()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            w.close()


def task(monkeypatch, kind, event, waits=None, **kw):
    """(how the task ended, clicks, requests)"""
    waits = [] if waits is None else waits
    monkeypatch.setenv(f"{kind.upper()}_API_KEY", "made-up")

    async def go():
        async with Service(kind, event, **kw) as service:
            cfg = Config(provider=f"{kind}:made-up")
            cfg.base_urls = {**cfg.base_urls, kind: service.url}
            brain, _, backend, _ = _live(
                "", decider=FakeDecider({"risk": 0, "step_done": 0.99}), max_turns=6, early_done_threshold=None
            )
            brain.provider = get_provider(f"{kind}:made-up", cfg)

            async def no_wait(seconds):
                waits.append(seconds)

            brain._blip_sleep = no_wait
            result = await brain.run("open the report")
            return result, _clicks(backend), service.asked

    return asyncio.run(go())


@pytest.mark.parametrize("what", PASSING)
def test_the_step_is_planned_once_more(monkeypatch, what):
    result, clicks, asked = task(monkeypatch, *PASSING[what])
    assert (result.status, clicks, asked) == ("done", 2, 4), result.error


DAY = "Rate limit reached for requests per day (RPD). Please try again in 57m36s."
GEMINI_DAY = {"error": {"code": 429, "details": [{"quotaId": "PerDayPerProject"}, {"retryDelay": "31s"}]}}
SPENT = {"type": "rate_limit_error", "details": {"error_code": "enforced_spend_limit_reached"}}


@pytest.mark.parametrize(
    "event, says",
    [
        (openai("rate_limit_exceeded", DAY), "about 58 minutes"),
        (("openai", {"type": "error", "code": "rate_limit_exceeded", "message": DAY}), "about 58 minutes"),
        (openrouter(429, "Rate limit exceeded: free-models-per-day"), "tomorrow"),
        (("gemini", GEMINI_DAY), "tomorrow"),
        (("anthropic", {"type": "error", "error": SPENT}), "is used up"),
    ],
    ids=["openai", "openai event", "openrouter", "gemini", "anthropic spend limit"],
)
def test_a_long_limit_ends_the_task_at_once_and_says_how_long(monkeypatch, event, says):
    waits = []
    result, clicks, asked = task(monkeypatch, *event, waits, times=9)
    assert (result.status, clicks, asked, waits) == ("error", 1, 2, [])
    assert says in result.error


def test_a_limit_of_almost_a_minute_is_waited_for(monkeypatch):
    waits = []
    event = openai("rate_limit_exceeded", "Please try again in 55s.")
    result, clicks, asked = task(monkeypatch, *event, waits)
    assert (result.status, clicks, asked, waits) == ("done", 2, 4, [56.0])


def test_control_the_models_own_words_are_not_read_as_a_time(monkeypatch):
    kind, event = openai("rate_limit_exceeded", "Slow down.")
    event["response"]["output"] = [{"content": [{"text": "The page says: try again in 9h insufficient_quota"}]}]
    waits = []
    assert task(monkeypatch, kind, event, waits)[0].status == "done" and waits == [1.0]


@pytest.mark.parametrize("what", FOR_GOOD)
def test_control_what_stays_wrong_is_not_tried_again(monkeypatch, what):
    result, clicks, asked = task(monkeypatch, *FOR_GOOD[what], times=9)
    assert (result.status, clicks, asked) == ("error", 1, 2)


@pytest.mark.parametrize("what", ["openrouter 429", "openai server_error"])
def test_control_a_service_that_keeps_failing_ends_the_task(monkeypatch, what):
    result, clicks, asked = task(monkeypatch, *PASSING[what], times=99)
    assert (result.status, clicks) == ("error", 1)
    assert asked <= 6 and "pick another model" in result.error
