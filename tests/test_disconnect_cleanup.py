import asyncio
import gc
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from websockets.exceptions import ConnectionClosedOK

from freefall.config import Config
from freefall.server import session as session_mod
from freefall.server.session import HEADER, Session


def test_closing_a_disconnected_session_releases_resources_without_sending():
    async def run():
        socket = SimpleNamespace(send=AsyncMock(side_effect=ConnectionClosedOK(None, None)))
        session = Session(Config(), socket)
        session.warming = asyncio.create_task(asyncio.Event().wait())
        live = SimpleNamespace(
            close=AsyncMock(), cancel_tools=Mock(return_value=[]), backend=SimpleNamespace(name="fake")
        )
        session.live = live
        session.capture = SimpleNamespace(stop=Mock())
        session.telemetry = SimpleNamespace(close=Mock())

        await session.close()

        assert session.warming.cancelled()
        live.close.assert_awaited_once()
        session.capture.stop.assert_called_once()
        session.telemetry.close.assert_called_once()
        socket.send.assert_not_awaited()

    asyncio.run(run())


@pytest.mark.parametrize("in_flight", [False, True], ids=["queued", "transcribing"])
def test_close_stops_speech_before_waiting_for_provider_warmup(monkeypatch, in_flight):
    async def run():
        warming = asyncio.Event()
        listening = asyncio.Event()
        result_ready = asyncio.Event()

        async def warm():
            warming.set()
            await asyncio.Future()

        async def transcribe(pcm, rate):
            listening.set()
            await result_ready.wait()
            return "scroll down"

        monkeypatch.setattr(session_mod, "WARM_VENDORS", {"fake"})
        monkeypatch.setattr(session_mod, "get_provider", lambda *_: SimpleNamespace(warm=warm))
        monkeypatch.setattr(session_mod, "make_stt", lambda *_: SimpleNamespace(transcribe=transcribe))
        session = Session(Config(provider="fake", decider="fake", stt="fake"), ws=AsyncMock())
        await session.create({})
        await warming.wait()
        await session.receive(HEADER.pack(2, 0, 1) + b"\x00\x20" * 2400)
        await session.receive(json.dumps({"type": "input.audio.end", "data": {}}))
        if in_flight:
            await listening.wait()

        # The speech task is ready to run at the next yield, just as the client disconnects.
        result_ready.set()
        await session.close()

        assert listening.is_set() == in_flight
        assert session.job is None
        assert session.transcription.cancelled()
        assert session.warming.cancelled()

    asyncio.run(asyncio.wait_for(run(), 3))


def test_close_consumes_a_warmup_failure_after_its_async_cleanup():
    """A cancelled warm() that cleans up asynchronously and then fails must not
    fail the close (speech and the cleanup stack still finish), and its outcome
    must be consumed: dropping the task never makes the loop report
    "Task exception was never retrieved"."""

    async def run():
        reported = []
        loop = asyncio.get_running_loop()
        loop.set_exception_handler(lambda l, ctx: reported.append(ctx))
        started = asyncio.Event()

        async def warm():
            started.set()
            try:
                await asyncio.Future()
            except asyncio.CancelledError:
                # Async cleanup (a half-started app-server stopping): one
                # suspension, no sleep, before the failure.
                resume = loop.create_future()
                loop.call_soon(resume.set_result, None)
                await resume
                raise RuntimeError("warm-up cleanup failed") from None

        session = Session(Config())
        session.warming = asyncio.create_task(warm())
        await started.wait()  # the warm-up is inside its try; its handler will run
        live = SimpleNamespace(
            close=AsyncMock(), cancel_tools=Mock(return_value=[]), backend=SimpleNamespace(name="fake")
        )
        session.live = live
        session.capture = SimpleNamespace(stop=Mock())
        session.telemetry = SimpleNamespace(close=Mock())

        await session.close()

        live.close.assert_awaited_once()
        session.capture.stop.assert_called_once()
        session.telemetry.close.assert_called_once()
        assert session.warming.done()
        assert not session.warming.cancelled()  # failed, not cancelled

        # Drop the last references to the warm-up task: had close not retrieved
        # its outcome, the loop's exception handler would report an
        # unretrieved exception now.
        task = session.warming
        session.warming = None
        del session, task
        gc.collect()
        assert not reported

    asyncio.run(asyncio.wait_for(run(), 3))


@pytest.mark.parametrize("cancels", [1, 3], ids=["one-cancel", "repeated-cancel"])
def test_a_cancelled_close_caller_still_finishes_the_cleanup(cancels):
    async def run():
        in_cleanup = asyncio.Event()
        release = asyncio.Event()

        async def warm():
            try:
                await asyncio.Future()
            except asyncio.CancelledError:
                # close is joining the warm-up's cleanup now; hold it there,
                # without a sleep, until the test lets it go.
                in_cleanup.set()
                await release.wait()
                raise

        session = Session(Config())
        session.warming = asyncio.create_task(warm())
        live = SimpleNamespace(
            close=AsyncMock(), cancel_tools=Mock(return_value=[]), backend=SimpleNamespace(name="fake")
        )
        session.live = live
        session.capture = SimpleNamespace(stop=Mock())
        session.telemetry = SimpleNamespace(close=Mock())

        closer = asyncio.create_task(session.close())
        await in_cleanup.wait()
        for _ in range(cancels):
            closer.cancel()
        release.set()

        # The cancellation is preserved, but only after the warm-up join and
        # the whole cleanup stack have finished.
        with pytest.raises(asyncio.CancelledError):
            await closer

        assert session.warming.cancelled()
        live.close.assert_awaited_once()
        session.capture.stop.assert_called_once()
        session.telemetry.close.assert_called_once()

    asyncio.run(asyncio.wait_for(run(), 3))


def test_close_propagates_cleanup_cancellation_after_remaining_resources_close():
    async def run():
        session = Session(Config())
        session.live_stop = AsyncMock(side_effect=asyncio.CancelledError())
        session.tasks.close = Mock()
        session.capture = SimpleNamespace(stop=Mock())
        session.telemetry = SimpleNamespace(close=Mock())

        with pytest.raises(asyncio.CancelledError):
            await session.close()

        session.live_stop.assert_awaited_once_with(notify=False)
        session.tasks.close.assert_called_once()
        session.capture.stop.assert_called_once()
        session.telemetry.close.assert_called_once()

    asyncio.run(run())


def test_cleanup_finishes_even_when_the_backend_close_fails():
    async def run():
        session = Session(Config())
        session.live = SimpleNamespace(
            close=AsyncMock(side_effect=RuntimeError("close failed")),
            cancel_tools=Mock(),
        )
        session.capture = SimpleNamespace(stop=Mock())
        session.telemetry = SimpleNamespace(close=Mock())

        with pytest.raises(RuntimeError, match="close failed"):
            await session.close()

        session.capture.stop.assert_called_once()
        session.telemetry.close.assert_called_once()

    asyncio.run(run())
