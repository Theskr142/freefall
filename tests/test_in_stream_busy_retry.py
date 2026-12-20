"""A busy server gets the same single retry whether it says so in the HTTP
status or inside the stream.

A 503 before any line of a turn went out has been planned once more for a
while. Anthropic's "overloaded" (HTTP 529, or an SSE error event of type
overloaded_error after HTTP 200) ended the task at once, as did an error event
with code 503 inside a Gemini or Chat Completions stream (OpenRouter sends
errors that way). Now they get the same single retry, only before any line of
the turn went out, and a second failure says what to do. A 4xx, a missing code
and other error types are unchanged. Offline: the real adapters over an
in-memory HTTP transport, a recording input backend, no model or real input.
"""

import asyncio
import json

import httpx
import pytest

from freefall.decide.fake import FakeDecider
from freefall.providers import _http
from freefall.providers.anthropic import AnthropicProvider
from freefall.providers.base import ProviderError, blip_delay, next_step
from freefall.providers.gemini import GeminiProvider
from freefall.providers.openai_compatible import OpenAICompatibleProvider
from test_brain import _clicks, _live

URL = "https://model.example.invalid"
BUSY = "Try again in a minute or pick another model."


def sse(*events):
    return "".join(f"data: {json.dumps(event)}\n\n" for event in events)


class Anthropic:
    make = staticmethod(lambda: AnthropicProvider("fixture", "key", URL))
    done = sse(
        {"type": "content_block_delta", "delta": {"type": "text_delta", "text": 'done "checked"\n'}},
        {"type": "message_stop"},
    )

    @staticmethod
    def error(kind):
        return {"type": "error", "error": {"type": kind, "message": "synthetic"}}

    @staticmethod
    def text(line):
        return {"type": "content_block_delta", "delta": {"type": "text_delta", "text": line}}


class Gemini:
    make = staticmethod(lambda: GeminiProvider("gemini-2.5-flash", "key", URL, thinking=None))
    done = sse({"candidates": [{"content": {"parts": [{"text": 'done "checked"\n'}]}, "finishReason": "STOP"}]})

    @staticmethod
    def error(code, status="UNAVAILABLE"):
        return {"error": {"code": code, "status": status, "message": "synthetic"}}

    @staticmethod
    def text(line):
        return {"candidates": [{"content": {"parts": [{"text": line}]}}]}


class Chat:
    make = staticmethod(lambda: OpenAICompatibleProvider("m", "key", URL))
    done = sse(
        {"choices": [{"delta": {"content": 'done "checked"\n'}}]}, {"choices": [{"delta": {}, "finish_reason": "stop"}]}
    )

    @staticmethod
    def error(code, kind="server_error"):
        return {"error": {"code": code, "type": kind, "message": "synthetic"}}


stream = sse  # a reply that begins with HTTP 200: its SSE body


def http(status):
    """A reply that fails with this HTTP status (and Retry-After: 2)."""
    return status


def run(monkeypatch, api, *replies):
    """One turn against scripted replies: result, request count, waits, clicks."""

    async def go():
        brain, _, backend, _ = _live(
            "", decider=FakeDecider({"risk": 0, "step_done": 0.99}), max_turns=1, early_done_threshold=None
        )
        calls, waits = [], []

        def respond(request):
            calls.append(request)
            reply = replies[min(len(calls), len(replies)) - 1]
            if isinstance(reply, int):
                return httpx.Response(reply, headers={"retry-after": "2"}, json=Anthropic.error("overloaded_error"))
            return httpx.Response(200, headers={"content-type": "text/event-stream"}, text=reply)

        async def wait(seconds):
            waits.append(seconds)

        try:
            async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
                monkeypatch.setattr(_http, "client", lambda _base: client)
                brain.provider = api.make()
                brain._blip_sleep = wait
                result = await brain.run("check the page")
            return result, len(calls), waits, _clicks(backend)
        finally:
            brain.tasks.close()

    return asyncio.run(go())


BUSY_CASES = {
    "anthropic-http-529": (Anthropic, http(529), 2.0),  # Retry-After honoured
    "anthropic-in-band-overloaded": (Anthropic, stream(Anthropic.error("overloaded_error")), 1.0),
    "anthropic-http-503-control": (Anthropic, http(503), 2.0),  # unchanged
    "gemini-in-stream-503": (Gemini, stream(Gemini.error(503)), 1.0),
    "chat-in-stream-503": (Chat, stream(Chat.error(503)), 1.0),
}


@pytest.mark.parametrize("case", list(BUSY_CASES))
def test_a_busy_server_before_any_line_is_planned_once_more(monkeypatch, case):
    api, failure, wait = BUSY_CASES[case]
    result, calls, waits, clicks = run(monkeypatch, api, failure, api.done)
    assert waits == [wait], result.error
    assert calls == 2
    assert result.status != "error", result.error
    assert clicks == 0


NOT_BUSY_CASES = {
    "anthropic-http-400": (Anthropic, http(400)),
    "anthropic-in-band-rate-limit": (Anthropic, stream(Anthropic.error("rate_limit_error"))),
    "anthropic-in-band-api-error": (Anthropic, stream(Anthropic.error("api_error"))),
    "gemini-in-stream-400": (Gemini, stream(Gemini.error(400, "INVALID_ARGUMENT"))),
    "gemini-in-stream-429": (Gemini, stream(Gemini.error(429, "RESOURCE_EXHAUSTED"))),
    "gemini-in-stream-no-code": (Gemini, stream({"error": {"status": "UNAVAILABLE"}})),
    "chat-in-stream-400": (Chat, stream(Chat.error(400, "invalid_request_error"))),
    # A relay passing an Anthropic body through in a 4xx event: its code decides.
    "chat-in-stream-429-naming-overloaded": (
        Chat,
        stream({"error": {"code": 429, "message": "Provider returned error: overloaded_error"}}),
    ),
    "chat-in-stream-text-code": (Chat, stream(Chat.error("503"))),
    "chat-in-stream-string-error": (Chat, stream({"error": "overloaded"})),
}


@pytest.mark.parametrize("case", list(NOT_BUSY_CASES))
def test_other_errors_are_not_taken_for_a_busy_server(monkeypatch, case):
    api, failure = NOT_BUSY_CASES[case]
    result, calls, waits, _ = run(monkeypatch, api, failure, api.done)
    assert waits == [] and calls == 1
    assert result.status == "error"


@pytest.mark.parametrize(
    "api, failure",
    [
        (Anthropic, http(529)),
        (Anthropic, stream(Anthropic.error("overloaded_error"))),
        (Gemini, stream(Gemini.error(503))),
        (Chat, stream(Chat.error(503))),
    ],
    ids=["anthropic-http-529", "anthropic-in-band-overloaded", "gemini-in-stream-503", "chat-in-stream-503"],
)
def test_a_second_busy_reply_ends_the_task_with_what_to_do(monkeypatch, api, failure):
    result, calls, waits, _ = run(monkeypatch, api, failure, failure)
    assert calls == 2 and len(waits) == 1
    assert result.status == "error"
    assert result.error.startswith(BUSY)
    assert "after one retry" in result.error


@pytest.mark.parametrize(
    "api, cut",
    [
        (Anthropic, stream(Anthropic.text("click 100 200\n"), Anthropic.error("overloaded_error"))),
        (Gemini, stream(Gemini.text("click 100 200\n"), Gemini.error(503))),
    ],
    ids=["anthropic", "gemini"],
)
def test_never_again_once_a_line_of_the_turn_went_out(monkeypatch, api, cut):
    result, calls, waits, _ = run(monkeypatch, api, cut, api.done)
    assert calls == 1 and waits == [], "a line of the turn was handed on: planning again could repeat it"
    assert result.status == "error"


def test_a_refused_key_is_not_retried(monkeypatch):
    result, calls, waits, _ = run(monkeypatch, Anthropic, http(401), Anthropic.done)
    assert calls == 1 and waits == []
    assert result.error.startswith("Re-enter the key")


def test_classification():
    from freefall.providers.base import stream_status  # new here

    in_band = ProviderError("Anthropic error: overloaded_error")
    assert blip_delay(in_band) == 1.0
    assert next_step(in_band) == BUSY
    assert blip_delay(ProviderError("HTTP 529 from api.anthropic.com: overloaded", status=529, retry_after=30)) == 5.0
    assert next_step(ProviderError("HTTP 529 from api.anthropic.com: overloaded", status=529)) == BUSY
    # Its status decides for an HTTP error, whatever its body names.
    named = ProviderError('HTTP 400 from api.anthropic.com: {"type": "overloaded_error"}', status=400)
    assert blip_delay(named) is None and next_step(named) is None
    for other in ("rate_limit_error", "api_error", "overloaded"):
        assert blip_delay(ProviderError(f"Anthropic error: {other}")) is None
    # Another provider's message quoting the type is not Anthropic's in-band error.
    for text in (
        "openai-compatible error: Provider returned error: overloaded_error",
        'openai-compatible error: {"type":"error","error":{"type":"overloaded_error"}}',
    ):
        assert blip_delay(ProviderError(text)) is None and next_step(ProviderError(text)) is None
    # In a stream: only a busy server's code becomes a status.
    assert [stream_status(c) for c in (500, 502, 503, 504, 529)] == [500, 502, 503, 504, 529]
    for code in (400, 401, 403, 404, 429, 501, None, "503", 503.0, True):
        assert stream_status(code) is None
