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
    """The message comes when it fails for good: a busy service and a dropped
    connection get a second try first."""
    monkeypatch.setattr("freefall.providers.base.BLIP_WAIT_S", 0.0)
    session.start = AsyncMock()
    twice = failure == 503 or isinstance(failure, (httpx.ConnectError, httpx.ReadError))
    replies = iter([failure] * (2 if twice else 1) + [200])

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


@pytest.fixture
def service(session, monkeypatch):
    """A made-up speech service: it gives `replies` in order, then writes the
    words down. `asked` has the size of every recording it got."""
    replies, asked = [], []

    def respond(request):
        asked.append(len(request.content))
        reply = replies.pop(0) if replies else httpx.Response(200, json={"text": "write the list down"})
        if isinstance(reply, Exception):
            raise reply
        return reply

    client = httpx.AsyncClient(transport=httpx.MockTransport(respond))
    monkeypatch.setattr(stt, "client", lambda _: client)
    monkeypatch.setattr(local_speech, "downloaded", lambda **kw: None)
    session.start = AsyncMock()
    return replies, asked


@pytest.mark.parametrize(
    ("failure", "wait"),
    [
        (httpx.Response(503, json={"error": "busy"}), 1.0),
        (httpx.Response(429, headers={"retry-after": "3"}, json={"error": "slow down"}), 3.0),
        (httpx.Response(429, headers={"retry-after": "600"}, json={"error": "slow down"}), 5.0),
        (httpx.RemoteProtocolError("dropped"), 1.0),
    ],
)
@pytest.mark.parametrize("vendor", ["openai-compatible:test", "gemini:test", "deepseek:asr"])
def test_a_talk_survives_one_moment_of_failure(session, service, monkeypatch, failure, wait, vendor):
    replies, asked = service
    replies.append(failure)
    if vendor.startswith("gemini"):
        text = {"candidates": [{"content": {"parts": [{"text": "write the list down"}]}}]}
        replies.append(httpx.Response(200, json=text))
    monkeypatch.setenv("GEMINI_API_KEY", "made-up-key")
    monkeypatch.setenv("DEEPSEEK_API_KEY", "made-up-key")
    session.cfg.stt = vendor
    waits = []

    async def sleep(seconds):
        waits.append(seconds)

    async def run():
        with patch("freefall.server.session.asyncio.sleep", sleep):
            await session.listen(SPEECH)

    asyncio.run(run())
    assert session.start.await_args.args[0] == "write the list down"
    session.emit.assert_not_awaited()
    assert waits == [wait] and len(asked) == 2 and asked[0] == asked[1]


@pytest.mark.parametrize(
    "failure",
    [httpx.Response(401, json={"error": "bad key"}), httpx.Response(400, json={}), httpx.ReadTimeout("30 s")],
)
def test_no_second_try_for_a_refused_key_or_after_a_timeout(session, service, failure):
    replies, asked = service
    replies.append(failure)
    asyncio.run(session.listen(SPEECH))
    session.start.assert_not_awaited()
    session.emit.assert_awaited_once()
    assert len(asked) == 1


def test_a_downloaded_model_is_used_at_once(session, service, monkeypatch):
    replies, asked = service
    replies.append(httpx.Response(503, json={}))
    monkeypatch.setattr(local_speech, "downloaded", lambda **kw: "fake:hello")
    monkeypatch.setattr("freefall.server.session.second_try", lambda *a: pytest.fail("no wait here"))
    asyncio.run(session.listen(SPEECH))
    assert session.start.await_args.args[0] == "hello" and len(asked) == 1


def test_stop_ends_the_wait_for_the_second_try(session, service):
    replies, asked = service
    replies.append(httpx.Response(429, headers={"retry-after": "5"}, json={}))

    async def run():
        session.transcription = asyncio.create_task(session.listen(SPEECH))
        while not asked:
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.05)
        async with asyncio.timeout(1):
            await session.stop()
        assert session.transcription.cancelled()

    asyncio.run(run())
    session.start.assert_not_awaited()
    assert len(asked) == 1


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
