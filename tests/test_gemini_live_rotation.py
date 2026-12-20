"""Writers must wait for the replacement Live socket to finish setup."""

import asyncio
import json
from contextlib import asynccontextmanager
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
from websockets.exceptions import ConnectionClosedOK
from websockets.frames import Close

from freefall.providers.gemini_live import GeminiLiveSession, ProviderError
from freefall.types import Frame

SETUP = '{"setupComplete":{}}'
RESUME = '{"sessionResumptionUpdate":{"resumable":true,"newHandle":"h1"}}'
GO_AWAY = '{"goAway":{"timeLeft":"30s"}}'


@asynccontextmanager
async def _connected(trigger="go_away"):
    first, second = AsyncMock(), AsyncMock()
    end = ConnectionClosedOK(Close(1000, "rotating"), None) if trigger == "drop" else GO_AWAY
    first.__aenter__.return_value.recv.side_effect = [SETUP, RESUME, end]
    session = GeminiLiveSession(model="test", api_key="fixture", base_url="ws://example.invalid/BidiGenerateContent")
    with patch("freefall.providers.gemini_live.connect", side_effect=[first, second]):
        async with session:
            await session.recv_message()  # checkpoint
            if trigger == "go_away":
                await session.recv_message()
            yield session, first, second


def _hold_setup(ws):
    waiting = asyncio.Event()
    replies = asyncio.Queue()

    async def receive():
        waiting.set()
        return await replies.get()

    ws.recv.side_effect = receive
    return waiting, replies


@pytest.mark.parametrize("trigger", ["go_away", "drop", "reconnect"])
def test_live_rotation_waits_for_setup_before_sending_in_order(trigger):
    async def run():
        async with _connected(trigger) as (session, _, second):
            ws = second.__aenter__.return_value
            waiting, replies = _hold_setup(ws)
            finite = trigger == "reconnect"
            read = asyncio.create_task(session.reconnect() if finite else session.recv_message())
            await waiting.wait()
            answer = {"id": "t1", "name": "task", "response": {"ok": True}}
            reply = asyncio.create_task(session.send_tool_response([answer]))
            skipped = asyncio.create_task(session.send_text("cancelled"))
            follow_up = asyncio.create_task(session.send_text("next"))
            await asyncio.sleep(0)
            ws.send.assert_awaited_once()  # setup only
            skipped.cancel()
            with pytest.raises(asyncio.CancelledError):
                await skipped
            replies.put_nowait(SETUP)
            replies.put_nowait('{"serverContent":{"turnComplete":true}}')
            await asyncio.gather(reply, follow_up)
            if finite:
                assert await read is True
            else:
                assert await read == {"serverContent": {"turnComplete": True}}
        setup, result, text = [json.loads(c.args[0]) for c in ws.send.await_args_list]
        assert setup["setup"]["sessionResumption"] == {"handle": "h1"}
        assert result == {"toolResponse": {"functionResponses": [answer]}}
        assert text == {"realtimeInput": {"text": "next"}}

    asyncio.run(asyncio.wait_for(run(), 2))


def test_live_writer_queued_on_old_socket_rechecks_after_rotation():
    async def run():
        draining = asyncio.Event()
        release = asyncio.Event()

        async def finish_send(payload):
            draining.set()
            await release.wait()

        async def close(*args):
            release.set()
            await active
            await asyncio.sleep(0)  # let the queued writer acquire the lock

        async with _connected() as (session, first, second):
            old = first.__aenter__.return_value
            new = second.__aenter__.return_value
            new.recv.side_effect = [SETUP, '{"serverContent":{}}']
            first.__aexit__.side_effect = close
            old.send.side_effect = finish_send
            active = asyncio.create_task(session.send_text("in flight"))
            await draining.wait()
            queued = asyncio.create_task(session.send_text("queued"))
            await asyncio.sleep(0)
            await session.recv_message()
            await asyncio.gather(active, queued)
        assert old.send.await_count == 2  # setup and the in-flight send
        assert new.send.await_count == 2
        assert json.loads(new.send.await_args.args[0]) == {"realtimeInput": {"text": "queued"}}

    asyncio.run(asyncio.wait_for(run(), 2))


@pytest.mark.parametrize("stop", ["cancel_read", "reject_setup", "close_during_open"])
def test_live_unfinished_rotation_releases_waiting_writer(stop):
    async def run():
        waiting = asyncio.Event()
        release = asyncio.Event()

        async def pause(*args):
            waiting.set()
            await release.wait()
            return ws if stop == "close_during_open" else '{"error":{"status":"INVALID_ARGUMENT"}}'

        async with _connected() as (session, first, second):
            ws = second.__aenter__.return_value
            if stop == "close_during_open":
                second.__aenter__.side_effect = pause
            else:
                ws.recv.side_effect = pause
            read = asyncio.create_task(session.recv_message())
            await waiting.wait()
            writer = asyncio.create_task(session.send_text("pending"))
            await asyncio.sleep(0)
            if stop == "cancel_read":
                read.cancel()
            elif stop == "close_during_open":
                await session.close()
                second.__aexit__.assert_not_awaited()
            release.set()
            with pytest.raises(asyncio.CancelledError if stop == "cancel_read" else ProviderError):
                await read
            with pytest.raises(ProviderError):
                await writer
            second.__aexit__.assert_awaited_once()
        assert all("setup" in json.loads(c.args[0]) for c in ws.send.await_args_list)

    asyncio.run(asyncio.wait_for(run(), 2))


def _slow_close(cm):
    """The old socket's close handshake runs until `release` is set, as one
    can for the whole websockets close_timeout (10 s)."""
    closing = asyncio.Event()
    release = asyncio.Event()

    async def close(*args):
        closing.set()
        await release.wait()

    cm.__aexit__.side_effect = close
    return closing, release


def test_a_slow_old_socket_close_does_not_hold_back_the_new_socket_or_its_senders():
    async def run():
        async with _connected() as (session, first, second):
            new = second.__aenter__.return_value
            closing, release = _slow_close(first)
            waiting, replies = _hold_setup(new)
            read = asyncio.create_task(session.recv_message())
            await waiting.wait()  # the new socket is open while the old one still closes
            await closing.wait()
            audio = asyncio.create_task(session.send_audio(b"\x01\x00" * 160))
            frame = asyncio.create_task(session.send_frame(Frame(jpeg=b"\xff\xd8jpeg", width=2, height=2, t=0.0)))
            await asyncio.sleep(0)
            replies.put_nowait(SETUP)
            replies.put_nowait('{"serverContent":{"turnComplete":true}}')
            assert await read == {"serverContent": {"turnComplete": True}}
            assert await frame is True
            await audio
            sent = [json.loads(c.args[0]) for c in new.send.await_args_list]
            assert not release.is_set()  # all of it before the old close finished
            release.set()
        assert "setup" in sent[0]
        assert sent[1]["realtimeInput"]["audio"]["mimeType"] == "audio/pcm;rate=16000"
        assert sent[2]["realtimeInput"]["video"]["mimeType"] == "image/jpeg"
        assert len(sent) == 3
        first.__aexit__.assert_awaited_once()

    asyncio.run(asyncio.wait_for(run(), 2))


def test_close_waits_for_a_replaced_socket_that_is_still_closing():
    async def run():
        async with _connected() as (session, first, second):
            new = second.__aenter__.return_value
            closing, release = _slow_close(first)
            waiting, replies = _hold_setup(new)
            read = asyncio.create_task(session.recv_message())
            await waiting.wait()
            await closing.wait()
            writer = asyncio.create_task(session.send_text("pending"))
            await asyncio.sleep(0)
            shut = asyncio.create_task(session.close())
            with pytest.raises(ProviderError):
                await writer  # woken at once, not after the old close
            second.__aexit__.assert_awaited_once()
            replies.put_nowait(SETUP)
            with pytest.raises(ProviderError):
                await read
            await asyncio.sleep(0)
            assert not shut.done()
            release.set()
            await shut
        first.__aexit__.assert_awaited_once()
        assert all("setup" in json.loads(c.args[0]) for c in new.send.await_args_list)

    asyncio.run(asyncio.wait_for(run(), 2))


def test_close_drops_a_replaced_socket_whose_close_stalls():
    """Stopping Live right after a rotation must not wait out the old socket's
    close_timeout, and no close may keep running after the session."""

    async def run():
        with patch("freefall.providers.gemini_live.OLD_SOCKET_CLOSE_WAIT_S", 0.05):
            async with _connected() as (session, first, second):
                old = first.__aenter__.return_value
                old.transport = MagicMock()
                new = second.__aenter__.return_value
                new.recv.side_effect = [SETUP, '{"serverContent":{}}']
                closing, release = _slow_close(first)  # never released
                assert await session.recv_message() == {"serverContent": {}}
                await closing.wait()
                old_close = set(session._closing)
                assert len(old_close) == 1
                loop = asyncio.get_running_loop()
                started = loop.time()
                await session.close()
                assert loop.time() - started < 0.5
                old.transport.abort.assert_called_once_with()
                second.__aexit__.assert_awaited_once()
                assert all(task.cancelled() for task in old_close)
                assert not session._closing
                assert not [t for t in asyncio.all_tasks() if t.get_coro().__name__ == "_exit_quietly"]
                assert not release.is_set()

    asyncio.run(asyncio.wait_for(run(), 2))


def test_stalled_rotation_has_one_send_deadline_and_does_not_replay_timed_out_writes():
    async def run():
        async with _connected() as (session, _, second):
            ws = second.__aenter__.return_value
            waiting, replies = _hold_setup(ws)
            read = asyncio.create_task(session.recv_message())
            await waiting.wait()
            with patch("freefall.providers.gemini_live.asyncio", wraps=asyncio) as clock:
                clock.timeout_at.side_effect = lambda deadline: asyncio.timeout(0)
                for text in ("first", "second"):
                    with pytest.raises(ProviderError, match="timed out"):
                        await session.send_text(text)
                assert clock.timeout_at.call_args_list[0] == clock.timeout_at.call_args_list[1]
            replies.put_nowait(SETUP)
            replies.put_nowait('{"serverContent":{}}')
            await read
            await session.send_text("fresh")
        assert ws.send.await_count == 2
        assert json.loads(ws.send.await_args.args[0]) == {"realtimeInput": {"text": "fresh"}}

    asyncio.run(asyncio.wait_for(run(), 2))
