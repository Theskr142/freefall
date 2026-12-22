"""Gemini speech responses must yield at most one complete request."""

import asyncio
from unittest.mock import AsyncMock

import httpx
import pytest

from freefall.audio import stt
from freefall.config import Config
from freefall.server.session import Session

PCM = b"\x00\x20" * 2400


def candidate(text, reason="STOP"):
    return {"finishReason": reason, "content": {"parts": [{"text": text}]}}


def transcribe(monkeypatch, response):
    async def run():
        transport = httpx.MockTransport(lambda _: httpx.Response(200, json=response))
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(stt, "client", lambda _: client)
            model = stt.GeminiTranscription("test", "fixture", "https://example.invalid")
            return await model.transcribe(PCM, 24000)

    return asyncio.run(run())


@pytest.mark.parametrize(
    ("response", "message"),
    [
        ({"candidates": [candidate("scroll down", "MAX_TOKENS")]}, "output limit"),
        ({"candidates": [{"finishReason": "MAX_TOKENS"}]}, "output limit"),
        ({"candidates": [candidate("scroll down", "SAFETY")]}, "did not complete"),
        ({"candidates": [candidate("scroll down", "FINISH_REASON_UNSPECIFIED")]}, "did not complete"),
        ({"promptFeedback": {"blockReason": "SAFETY"}}, "blocked"),
        ({"candidates": []}, "single transcription"),
        ({"candidates": [candidate("scroll "), candidate("down")]}, "single transcription"),
    ],
    ids=["truncated", "empty-truncated", "filtered", "unfinished", "blocked", "missing", "alternatives"],
)
def test_unsuccessful_or_ambiguous_transcript_is_an_error(monkeypatch, response, message):
    with pytest.raises(RuntimeError, match=message) as error:
        transcribe(monkeypatch, response)
    assert "scroll" not in str(error.value)


def test_complete_transcript_joins_visible_parts_and_allows_silence(monkeypatch):
    parts = [{"text": " scroll "}, {"thought": True, "text": "hidden"}, {"text": "down "}]
    complete = {"finishReason": "STOP", "content": {"parts": parts}}
    response = {"candidates": [complete], "promptFeedback": {"blockReason": "BLOCK_REASON_UNSPECIFIED"}}
    assert transcribe(monkeypatch, response) == "scroll down"
    assert transcribe(monkeypatch, {"candidates": [candidate("")]}) == ""


def test_truncated_speech_cannot_start_a_task_and_next_request_works(monkeypatch):
    async def run():
        replies = iter([candidate("scroll down", "MAX_TOKENS"), candidate("open notes")])
        transport = httpx.MockTransport(lambda _: httpx.Response(200, json={"candidates": [next(replies)]}))
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(stt, "client", lambda _: client)
            monkeypatch.setenv("GEMINI_API_KEY", "fixture")
            session = Session(Config(stt="gemini:test", provider="fake", decider="fake"))
            session.start = AsyncMock()
            session.emit = AsyncMock()
            try:
                await session.listen(PCM)
                session.start.assert_not_awaited()
                session.emit.assert_awaited_once()
                assert session.emit.await_args.kwargs["code"] == "audio"
                assert "scroll" not in session.last_error

                await session.listen(PCM)
                session.start.assert_awaited_once()
                assert session.start.await_args.args[0] == "open notes"
            finally:
                await session.close()

    asyncio.run(run())
