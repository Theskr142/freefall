"""Offline checks for OpenAI Realtime failures in both session modes."""

import asyncio
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from websockets.exceptions import ConnectionClosed
from websockets.frames import Close

from freefall.live.agent import LiveAgent
from freefall.live.base import LiveEvent
from freefall.live.openai import OpenAIRealtimeBackend, why
from freefall.providers import openai_realtime
from freefall.providers.base import ProviderError

from test_live import local_session


@pytest.mark.parametrize("key", [None, ""])
def test_missing_key_fails_before_connecting(monkeypatch, key):
    if key is None:
        monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    else:
        monkeypatch.setenv("OPENAI_API_KEY", key)
    connect = Mock(side_effect=AssertionError("unexpected WebSocket connection"))
    monkeypatch.setattr(openai_realtime, "connect", connect)
    with pytest.raises(ProviderError, match="OPENAI_API_KEY"):
        asyncio.run(anext(openai_realtime.OpenAIRealtime().stream([])))
    connect.assert_not_called()


@pytest.mark.parametrize("response", [None, {}, {"status": None}])
def test_missing_single_turn_status_is_a_provider_error(monkeypatch, response):
    socket = AsyncMock()
    socket.recv.return_value = json.dumps({"type": "response.done", "response": response})
    connect = Mock(return_value=AsyncMock())
    connect.return_value.__aenter__.return_value = socket
    monkeypatch.setattr(openai_realtime, "connect", connect)
    provider = openai_realtime.OpenAIRealtime(api_key="dummy")
    with pytest.raises(ProviderError, match="status"):
        asyncio.run(anext(provider.stream([])))


def single_turn(monkeypatch, *frames):
    socket = AsyncMock()
    socket.recv.side_effect = frames
    connection = AsyncMock()
    connection.__aenter__.return_value = socket
    monkeypatch.setattr(openai_realtime, "connect", Mock(return_value=connection))
    provider = openai_realtime.OpenAIRealtime(api_key="dummy")

    async def read():
        return [text async for text in provider.stream([])]

    return asyncio.run(read())


@pytest.mark.parametrize(
    "frame,reason",
    [
        ("private detail", "a frame that is not JSON"),
        (b"\xff", "a frame that is not JSON"),
        ("[]", "a list instead of an event"),
        ("null", "a NoneType instead of an event"),
    ],
)
def test_bad_single_turn_frame_names_the_problem_without_the_contents(monkeypatch, frame, reason):
    with pytest.raises(ProviderError) as caught:
        single_turn(monkeypatch, frame)
    assert str(caught.value) == f"the realtime server sent {reason}"


@pytest.mark.parametrize(
    "event,code",
    [
        ({}, "unknown"),
        ({"error": "private detail"}, "unknown"),
        ({"error": {"message": "private detail"}}, "unknown"),
        ({"error": {"code": {"message": "private detail"}}}, "unknown"),
        ({"error": {"code": True}}, "unknown"),
        ({"error": {"code": False}}, "unknown"),
        ({"error": {"code": 429}}, "429"),
        ({"error": {"code": "quota", "message": "private detail"}}, "quota"),
    ],
)
def test_single_turn_error_reports_only_the_code(monkeypatch, event, code):
    with pytest.raises(ProviderError) as caught:
        single_turn(monkeypatch, json.dumps({"type": "error", **event}))
    assert str(caught.value) == f"Realtime error: {code}"


@pytest.mark.parametrize(
    "event", [{}, {"type": "response.output_text.delta"}, {"type": "response.output_text.delta", "delta": 1}]
)
def test_single_turn_skips_unusable_events_and_keeps_reading(monkeypatch, event):
    frames = [
        {"type": "response.output_text.delta", "delta": "first"},
        event,
        {"type": "response.output_text.delta", "delta": " second"},
        {"type": "response.done", "response": {"status": "completed"}},
    ]
    assert single_turn(monkeypatch, *map(json.dumps, frames)) == ["first", " second"]


@pytest.mark.parametrize(
    "status,errors",
    [
        ("failed", ["Realtime response: failed"]),
        ("incomplete", ["Realtime response: incomplete"]),
        (None, ["Realtime response missing status"]),
        ("completed", []),
        ("cancelled", []),
    ],
)
def test_live_summary_records_failures_and_keeps_the_next_turn(status, errors):
    async def run():
        backend = OpenAIRealtimeBackend(api_key="dummy")
        backend._ws = AsyncMock()
        backend._ws.recv.side_effect = [
            json.dumps({"type": "response.output_text.delta", "delta": "first"}),
            json.dumps(
                {
                    "type": "response.done",
                    "response": {
                        "status": status,
                        "status_details": {"error": {"message": "private detail"}},
                        "usage": {"output_tokens": 3},
                    },
                }
            ),
            json.dumps({"type": "response.output_text.delta", "delta": "second"}),
            json.dumps({"type": "response.done", "response": {"status": "completed", "usage": {"output_tokens": 2}}}),
        ]
        session = Mock(emit=AsyncMock())
        session.clock.now.return_value = 1.0
        agent = LiveAgent(session, backend, Mock(stats={}), None)
        turns = 0
        async for event in backend.events():
            await agent._on_event(event)
            if event.kind == "turn_complete":
                turns += 1
                if turns == 2:
                    break
        return agent.summary(), [(c.args[0], c.kwargs) for c in session.emit.await_args_list]

    summary, sent = asyncio.run(run())
    unfinished = status in ("failed", "incomplete")
    # The app gets the reason, the run notes only the outcome.
    told = [d for kind, d in sent if kind == "error"]
    assert told == [
        {"code": "live", "message": "Live did not finish its answer: private detail"},
    ] * int(unfinished)
    # What came of an unfinished answer stays partial.
    final = [d["text"] for kind, d in sent if kind == "live.transcript" and d["final"]]
    assert final == (["second"] if unfinished or status == "cancelled" else ["first", "second"])
    assert summary["usage"]["out_text"] == 5
    assert summary["interrupts"] == int(status == "cancelled")
    assert summary["errors"] == errors


@pytest.mark.parametrize(
    "details,reason",
    [
        ({"error": {"message": "Slow down.", "code": "rate_limit"}}, "Slow down."),
        ({"error": {"code": "insufficient_quota"}}, "insufficient_quota"),
        ({"type": "incomplete", "reason": "max_output_tokens"}, "max_output_tokens"),
        ({"error": "text"}, "the service gave no reason"),
        (None, "the service gave no reason"),
    ],
)
def test_an_unfinished_response_names_its_reason(details, reason):
    assert why({"status_details": details}) == reason


QUOTA = "Gemini Live WebSocket closed (code=1011, reason=You exceeded your current quota)"
PART = "sk-pr" + "oj-Zk3vQ81nXw72bTq94LmR"  # made up, in two parts for the secret scanners
KEY = f"closed (3000): Incorrect API key provided: {PART}****wxyz. See https://h.example/keys?user=1"


@pytest.mark.parametrize(
    "events,want",
    [
        ([], "live session closed"),
        ([LiveEvent("error", text=QUOTA)], "live session closed: " + QUOTA),
        # Errors that Live survived are not why it ended.
        ([LiveEvent("error", text="late cancel"), LiveEvent("turn_complete")], "live session closed"),
        ([LiveEvent("error", text="late cancel"), "a while"], "live session closed"),
        ([LiveEvent("error", text="word " * 200)], "live session closed: " + "word " * 60),
    ],
)
def test_live_says_why_the_service_ended_it(monkeypatch, events, want):
    states = ended(monkeypatch, events)
    assert states[-1] == {"on": False, "provider": "fake:fixture", "error": want}


def test_the_reason_shows_no_part_of_a_key_or_address(monkeypatch):
    error = ended(monkeypatch, [LiveEvent("error", text=KEY)])[-1]["error"]
    assert error.startswith("live session closed: closed (3000): Incorrect API key provided: ")
    assert PART[8:20] not in error and "wxyz" not in error and "user=1" not in error


def ended(monkeypatch, events) -> list[dict]:
    """What the app hears when the service ends Live after these events."""

    async def run():
        s, _ = local_session()
        s.emit = AsyncMock()
        await s.live_start()
        agent, now = s.live, [100.0]
        # Only the clock Live reads: asyncio keeps the real one.
        monkeypatch.setattr("freefall.live.agent.time", SimpleNamespace(monotonic=lambda: now[0]))
        for ev in events:
            if ev == "a while":
                await asyncio.sleep(0.05)  # the event before is handled
                now[0] += 60
                continue
            agent.backend.q.put_nowait(ev)
        agent.backend.q.put_nowait(LiveEvent("closed"))
        await asyncio.wait_for(agent.loops[0], 2)
        assert s.live is None
        await s.close()
        return [c.kwargs for c in s.emit.await_args_list if c.args == ("live.state",)]

    return asyncio.run(run())


def service_error(code: str, message: str) -> str:
    return json.dumps({"type": "error", "error": {"code": code, "message": message}})


EXPIRED = service_error("session_expired", "Your session hit the maximum duration of 60 minutes.")
SPENT = service_error("insufficient_quota", "You exceeded your current quota.")
SPEECH = json.dumps({"type": "input_audio_buffer.speech_started"})


@pytest.mark.parametrize(
    "frames,app,notes",
    [
        # The words come first, the close has only a number or never arrives.
        (
            [EXPIRED, Close(1001, "")],
            ": Your session hit the maximum duration of 60 minutes.",
            ["session_expired", "closed (1001)"],
        ),
        ([SPENT, None], ": You exceeded your current quota.", ["insufficient_quota", "closed (1006)"]),
        ([SPENT, Close(4000, "wrong model")], ": wrong model", ["insufficient_quota", "closed (4000)"]),
        ([SPENT, "a while", Close(1000, "")], ": closed (1000)", ["insufficient_quota", "closed (1000)"]),
        ([SPENT, SPEECH, Close(1000, "")], ": closed (1000)", ["insufficient_quota", "closed (1000)"]),
        # A reason that quotes the key: not in the app, not in the notes.
        ([Close(3000, f"Incorrect API key provided: {PART}")], ": Incorrect API key provided: ", ["closed (3000)"]),
    ],
)
def test_live_names_the_words_that_came_just_before_the_close(monkeypatch, frames, app, notes):
    async def run():
        s, _ = local_session()
        s.emit = AsyncMock()
        await s.live_start()
        agent, now = s.live, [100.0]
        for t in agent.loops:
            t.cancel()
        monkeypatch.setattr("freefall.live.agent.time", SimpleNamespace(monotonic=lambda: now[0]))
        left = list(frames)

        async def recv():
            if left[0] == "a while":
                left.pop(0)
                now[0] += 60
            frame = left.pop(0)
            if isinstance(frame, str):
                return frame
            raise ConnectionClosed(frame, None)

        agent.backend = OpenAIRealtimeBackend(api_key="dummy")
        agent.backend._ws = SimpleNamespace(recv=recv)
        await agent._events()
        await s.close()
        ends = [c.kwargs for c in s.emit.await_args_list if c.args == ("live.state",)]
        return ends[-1]["error"], agent.summary()["errors"]

    error, errors = asyncio.run(run())
    assert error.startswith("live session closed" + app) and PART[8:20] not in error
    assert errors == notes


def test_the_close_reason_of_the_realtime_service_is_kept():
    async def run():
        backend = OpenAIRealtimeBackend(api_key="dummy")
        backend._ws = AsyncMock()
        backend._ws.recv.side_effect = ConnectionClosed(Close(1001, "session limit"), None)
        first = [ev async for ev in backend.events()]
        backend._ws.recv.side_effect = ConnectionClosed(None, None)
        return first + [ev async for ev in backend.events()]

    assert [(e.kind, e.text, e.args) for e in asyncio.run(run())] == [
        ("error", "closed (1001)", {"why": "session limit"}),
        ("closed", "", {}),
        ("error", "closed (1006)", {"why": ""}),
        ("closed", "", {}),
    ]
