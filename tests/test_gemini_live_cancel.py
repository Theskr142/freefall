"""Cancelling a Gemini Live turn must leave no reader or output behind."""

import asyncio
import json
from unittest.mock import AsyncMock, patch

import pytest
from websockets.exceptions import ConcurrencyError

from freefall.providers.base import Message, ProviderError, StreamTiming
from freefall.providers.gemini_live import GeminiLiveProvider, GeminiLiveSession


@pytest.mark.parametrize("stop", ["caller", "session", "competing_read", "timeout"])
def test_cancelled_read_releases_the_socket_for_the_next_turn(stop):
    async def run():
        session = GeminiLiveSession(model="test", api_key="fixture")
        waiting = asyncio.Event()
        released = asyncio.Event()

        async def recv():
            if waiting.is_set():
                if not released.is_set():
                    raise ConcurrencyError("two readers on one socket")
                return '{"serverContent":{"outputTranscription":{"text":"next"},"turnComplete":true}}'
            waiting.set()
            try:
                await asyncio.Event().wait()
            finally:
                released.set()

        session._ws = AsyncMock(recv=recv)
        timing = StreamTiming()
        if stop == "timeout":
            session.config.recv_timeout_s = 0.01
        turn = asyncio.create_task(anext(session.receive_turn(timing=timing)))
        await asyncio.wait_for(waiting.wait(), 2)
        if stop == "caller":
            turn.cancel()
            with pytest.raises(asyncio.CancelledError):
                await turn
        elif stop in {"session", "competing_read"}:
            if stop == "competing_read":
                with pytest.raises(ConcurrencyError):
                    await anext(session.receive_turn())
            await session.cancel()
            with pytest.raises(StopAsyncIteration):
                await asyncio.wait_for(turn, 2)
        else:
            with pytest.raises(ProviderError, match="receive timed out"):
                await turn
        assert released.is_set()
        assert timing.done_at is None
        session.config.recv_timeout_s = 2
        assert [s async for s in session.receive_turn()] == ["next"]

    asyncio.run(run())


@pytest.mark.parametrize("stop_after", [1, 2, 3])
def test_cancel_stops_inside_one_server_message(stop_after):
    async def run():
        session = GeminiLiveSession(model="test", api_key="fixture")
        content = {
            "modelTurn": {"parts": [{"text": "one"}, {"text": "two"}]},
            "outputTranscription": {"text": "three"},
            "turnComplete": True,
        }
        session._ws = AsyncMock()
        session._ws.recv.side_effect = [
            json.dumps({"serverContent": content}),
            '{"serverContent":{"outputTranscription":{"text":"fresh"},"turnComplete":true}}',
        ]
        timing = StreamTiming()
        seen = []
        async for delta in session.receive_turn(timing=timing):
            seen.append(delta)
            if len(seen) == stop_after:
                await session.cancel()
                assert [s async for s in session.receive_turn()] == ["fresh"]
        assert seen == ["one", "two", "three"][:stop_after]
        assert timing.done_at is None
        assert session._ws.recv.await_count == 2

    asyncio.run(run())


@pytest.mark.parametrize("phase", ["setup", "request"])
def test_cancel_during_request_does_not_start_reading_the_reply(phase):
    async def run():
        ws = AsyncMock()
        ws.recv.side_effect = ['{"setupComplete": {}}', '{"serverContent":{"turnComplete":true}}']
        sending = asyncio.Event()
        release = asyncio.Event()
        provider = GeminiLiveProvider(
            api_key="fixture", base_url="ws://example.invalid/BidiGenerateContent", on_interrupt=release.set
        )

        async def send(payload):
            msg = json.loads(payload)
            if (phase == "setup" and "setup" in msg) or (
                phase == "request" and msg.get("clientContent", {}).get("turnComplete")
            ):
                sending.set()
                await release.wait()

        ws.send.side_effect = send
        with patch("freefall.providers.gemini_live.connect") as connect:
            connect.return_value.__aenter__.return_value = ws
            turn = asyncio.create_task(anext(provider.stream([Message("user", "go")])))
            await asyncio.wait_for(sending.wait(), 2)
            await provider.cancel()
            with pytest.raises(StopAsyncIteration):
                await turn
        ws.recv.assert_awaited_once()  # setup only
        connect.return_value.__aexit__.assert_awaited_once()
        sent = [json.loads(call.args[0]) for call in ws.send.await_args_list]
        assert sum(bool(m.get("clientContent", {}).get("turnComplete")) for m in sent) == (phase == "request")
        assert provider.timing.done_at is None

    asyncio.run(run())
