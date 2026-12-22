"""Push-to-talk errors should say which part failed, even in the 40-character overlay."""

import asyncio
from unittest.mock import AsyncMock, patch

import httpx
import pytest

from freefall.audio import local_speech, stt
from freefall.config import Config
from freefall.providers.base import REFUSED
from freefall.server.session import OVERLAY_CHARS, SPEECH_REFUSED, Session

SPEECH = b"\x00\x10\x00\xf0" * 80


@pytest.fixture
def session():
    s = Session(Config(stt="openai-compatible:test"))
    s.emit = AsyncMock()
    yield s
    asyncio.run(s.close())


@pytest.mark.parametrize(
    ("failure", "reason"),
    [
        (503, "HTTP 503"),
        (httpx.ReadTimeout("private address"), "timed out"),
        (httpx.ConnectError("private address"), "reach"),
        (httpx.ReadError("private address"), "connection"),
        (RuntimeError("private provider detail"), "Transcription failed"),
    ],
)
def test_transcription_failure_and_retry(session, monkeypatch, failure, reason):
    session.start = AsyncMock()
    replies = iter([failure, 200])

    def respond(request):
        reply = next(replies)
        if isinstance(reply, Exception):
            raise reply
        return httpx.Response(reply, json={"text": "try again"} if reply == 200 else {"error": "private response"})

    async def run():
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            monkeypatch.setattr(stt, "client", lambda _: client)
            await session.listen(SPEECH)
            session.start.assert_not_awaited()
            session.emit.assert_awaited_once()
            message = session.emit.await_args.kwargs["message"]
            assert reason in message[:40] and "private" not in message

            await session.listen(SPEECH)
            session.start.assert_awaited_once()
            assert session.start.await_args.args[0] == "try again"

    asyncio.run(run())


@pytest.mark.parametrize(
    "status,error,words",
    [
        (401, dict(message="Incorrect API key provided", code="invalid_api_key"), "Speech key refused. See Settings."),
        (400, dict(message="API key not valid. Please pass a valid API key."), "Speech key refused. See Settings."),
        (
            403,
            dict(message="Project `proj_made_up` does not have access to model `gpt-4o-transcribe`"),
            "Your plan has no such speech model.",
        ),
        (402, dict(message="Insufficient credits"), "Your speech account needs credit."),
        (
            429,
            dict(message="You exceeded your current quota. " + "word " * 60, code="insufficient_quota"),
            "Your speech account needs credit.",
        ),
        (429, dict(message="Rate limit reached for whisper-large-v3"), "Speech limit reached. Wait a minute."),
        (404, dict(message="The model does not exist"), "Transcription failed (HTTP 404)."),
    ],
)
def test_a_refused_speech_call_says_what_is_wrong(session, monkeypatch, status, error, words):
    async def run():
        transport = httpx.MockTransport(lambda request: httpx.Response(status, json={"error": error}))
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(stt, "client", lambda _: client)
            await session.listen(SPEECH)
        assert session.emit.await_args.kwargs["message"] == words

    asyncio.run(run())


def test_a_filters_page_is_not_a_refused_speech_key(session, monkeypatch):
    async def run():
        transport = httpx.MockTransport(lambda request: httpx.Response(403, text="<html>Blocked</html>"))
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(stt, "client", lambda _: client)
            await session.listen(SPEECH)
        assert session.emit.await_args.kwargs["message"] == "Transcription failed (HTTP 403)."

    asyncio.run(run())


def test_every_refusal_has_words_that_fit_the_overlay():
    assert SPEECH_REFUSED.keys() == REFUSED.keys()
    assert max(map(len, SPEECH_REFUSED.values())) <= OVERLAY_CHARS


def test_on_device_failure_hides_model_details_but_keeps_setup_advice(session):
    session.cfg.stt = "whisper:small"
    for failure, message in (
        (RuntimeError("private path"), "On-device speech failed. Try typing."),
        (local_speech.LocalSpeechError("Download the model"), "Download the model"),
    ):
        session.emit.reset_mock()
        with patch.object(local_speech, "_run", side_effect=failure):
            asyncio.run(session.listen(SPEECH))
        session.emit.assert_awaited_once_with("error", code="audio", message=message, speech_fallback=True)


def test_local_whisper_connection_error_does_not_show_the_address(session, monkeypatch):
    session.cfg.stt = "whisper-local"
    monkeypatch.setenv("FREEFALL_WHISPER_LOCAL_BASE_URL", "http://127.0.0.1:8178/v1")

    def offline(request):
        raise httpx.ConnectError("private address")

    monkeypatch.setattr(
        stt.LocalWhisper, "_client", lambda _: httpx.AsyncClient(transport=httpx.MockTransport(offline))
    )
    asyncio.run(session.listen(SPEECH))
    # #544: names the missing local server (port public #628), still without the address.
    session.emit.assert_awaited_once_with(
        "error", code="audio", message="No local Whisper server. See Settings.", speech_fallback=True
    )


@pytest.mark.parametrize(
    ("text", "action", "message"),
    [
        ("private", "start", "Speech recognized. Task did not start."),
        ("stop", "stop", "Heard stop. Could not stop the task."),
    ],
)
def test_error_after_transcription_does_not_blame_speech(session, text, action, message):
    session.cfg.stt = f"fake:{text}"
    with patch.object(session, action, side_effect=RuntimeError("HTTP 503 private planner error")) as attempt:
        asyncio.run(session.listen(SPEECH))
        attempt.assert_awaited_once()
    session.emit.assert_awaited_once_with("error", code="audio", message=message)
