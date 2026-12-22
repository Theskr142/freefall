"""Long Live transcripts keep the same client and trace windows."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

from freefall.clock import SessionClock
from freefall.live.agent import LiveAgent
from freefall.live.base import LiveEvent
from freefall.live.fake import FakeLiveBackend


def replay(*events: LiveEvent, duplex=False):
    sent = []

    async def emit(kind, **data):
        if kind == "live.transcript":
            sent.append((data["role"], data["text"], data["final"]))

    async def run():
        clock = SimpleNamespace(now=lambda: 1.0) if duplex else SessionClock()
        session = SimpleNamespace(clock=clock, emit=emit, emit_media=AsyncMock(), stop=AsyncMock())
        backend = SimpleNamespace(full_duplex=True) if duplex else FakeLiveBackend()
        agent = LiveAgent(session, backend, None, None, speak=duplex)
        for event in events:
            await agent._on_event(event)
            assert len(agent.user_text) <= 400
            assert len(agent.agent_text) <= 400
        return sent, agent.trace

    return asyncio.run(run())


def test_long_user_transcript_replaces_the_partial_and_resets_on_speech_start():
    first = "猫" * 399
    partial = first + "✓a"
    long_final = "word " * 120
    sent, trace = replay(
        LiveEvent("transcript_in", text=first),
        LiveEvent("transcript_in", text="✓a"),
        LiveEvent("transcript_in", text="corrected", final=True),
        LiveEvent("transcript_in", text="!"),
        LiveEvent("transcript_in", text=long_final, final=True),
        LiveEvent("activity", active=True),
        LiveEvent("transcript_in", text="next"),
    )
    # A final text is whole, so what comes after it is the start of the next.
    expected = [
        (first, False),
        (partial, False),
        ("corrected", True),
        ("!", False),
        (long_final, True),
        ("next", False),
    ]
    assert sent == [("user", text[-400:], final) for text, final in expected]
    assert [e["user"] for e in trace if "user" in e] == [text[-200:] for text, _ in expected]


def test_reply_still_finishes_if_only_whitespace_remains_in_the_window():
    reply = "answer " * 80
    tail = "\t " * 201
    sent, trace = replay(
        LiveEvent("transcript_out", text=reply),
        LiveEvent("transcript_out", text="end"),
        LiveEvent("transcript_out", text=tail),
        LiveEvent("turn_complete"),
        LiveEvent("transcript_out", text=" "),
        LiveEvent("turn_complete"),
        LiveEvent("transcript_out", text="discard"),
        LiveEvent("interrupted"),
        LiveEvent("turn_complete"),
    )
    assert sent == [
        ("agent", reply[-400:], False),
        ("agent", (reply + "end")[-400:], False),
        ("agent", tail[-400:], False),
        ("agent", tail[-400:], True),
        ("agent", " ", False),
        ("agent", "discard", False),
    ]
    assert [e["agent"] for e in trace if "agent" in e] == [tail[-200:]]


def test_duplex_interrupts_discard_the_pending_final_transcript():
    sent, trace = replay(
        LiveEvent("transcript_out", text="talking"),
        LiveEvent("audio_out", audio=bytes(48000)),
        LiveEvent("activity", active=True),
        LiveEvent("turn_complete"),
        LiveEvent("transcript_out", text="another reply"),
        LiveEvent("transcript_in", text="Stop.", final=True),
        LiveEvent("turn_complete"),
        LiveEvent("activity", active=True),
        LiveEvent("transcript_out", text="new turn"),
        LiveEvent("turn_complete"),
        duplex=True,
    )
    assert [text for role, text, final in sent if role == "agent" and final] == ["new turn"]
    assert [e["agent"] for e in trace if "agent" in e] == ["new turn"]
    assert any(e.get("barge_in") for e in trace)
    assert any(e.get("spoken_stop") for e in trace)
