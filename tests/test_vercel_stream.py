"""Only completed Vercel tool calls can become Freefall commands."""

import asyncio

import pytest

from freefall.providers import vercel
from freefall.providers.base import Message, ProviderError


def call(index, name, arguments):
    return {"index": index, "function": {"name": name, "arguments": arguments}}


def stream(monkeypatch, *events):
    async def fake_sse(*args, **kwargs):
        for event in events:
            yield event

    monkeypatch.setattr(vercel, "sse_json", fake_sse)
    provider = vercel.VercelProvider("test/model", "dummy", "https://gateway.invalid/v1")
    return provider.stream([Message("user", "test")])


CLICK = call(0, "click", '{"x": 40, "y": 50}')


@pytest.mark.parametrize("reason,index", [("length", 0), ("content_filter", 0), (None, 0), ("tool_calls", 1)])
def test_unfinished_response_emits_no_tool_command(monkeypatch, reason, index):
    events = [{"choices": [{"delta": {"tool_calls": [CLICK]}}]}]
    if reason is not None:
        events.append({"choices": [{"index": index, "delta": {}, "finish_reason": reason}]})

    async def check():
        with pytest.raises(ProviderError, match="incomplete"):
            async for chunk in stream(monkeypatch, *events):
                pytest.fail(f"unexpected command {chunk!r}")

    asyncio.run(check())


@pytest.mark.parametrize("last", [call(1, "done", '{"text":'), call(1, "done", "[]"), call(1, "", "{}")])
def test_malformed_second_call_blocks_the_whole_batch(monkeypatch, last):
    event = {"choices": [{"delta": {"tool_calls": [CLICK, last]}, "finish_reason": "tool_calls"}]}

    async def check():
        with pytest.raises(ProviderError, match="invalid"):
            async for chunk in stream(monkeypatch, event):
                pytest.fail(f"unexpected command {chunk!r}")

    asyncio.run(check())


@pytest.mark.parametrize("reason", ["tool_calls", "stop"])
def test_successful_finish_can_follow_the_last_fragment(monkeypatch, reason):
    events = [
        {"choices": [{"delta": {"tool_calls": [call(1, "done", "{}"), call(0, "click", '{"x":')]}}]},
        {"choices": [{"delta": {"tool_calls": [call(0, "", ' 40, "y": 50}')]}}]},
        {"choices": [{"delta": {}, "finish_reason": reason}]},
        {"choices": [], "usage": {"completion_tokens": 10}},
    ]

    async def check():
        return [chunk async for chunk in stream(monkeypatch, *events)]

    assert asyncio.run(check()) == ["\nclick 40 50\n", "\ndone\n"]


def test_text_deltas_still_stream_without_a_tool_finish(monkeypatch):
    events = [{"choices": [{"delta": {"content": text}}]} for text in ("hello", " world")]

    async def check():
        return [chunk async for chunk in stream(monkeypatch, *events)]

    assert asyncio.run(check()) == ["hello", " world"]
