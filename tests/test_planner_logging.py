"""Planner work and observable results with and without a run log."""

import asyncio
import weakref
from unittest.mock import Mock

from freefall.brain import loop
from freefall.clock import ActionTiming
from freefall.providers.base import Delta, StreamTiming
from freefall.telemetry import Telemetry, read_run

from test_brain import make


def test_no_log_builds_only_the_model_context(monkeypatch):
    build = Mock(wraps=loop.build_context)
    monkeypatch.setattr(loop, "build_context", build)
    brain, provider, _, _ = make(["click 5 5\n", 'done "ok"\n'])
    brain.hints.append("A private hint")
    brain.private_hints.append("A private hint")
    result = asyncio.run(brain.run("find the button"))
    assert result.status == "done"
    assert build.call_count == len(provider.calls) == 2
    assert all("A private hint" in call["messages"][1].content for call in provider.calls)


def test_no_log_keeps_action_clocks_without_serializing_them(monkeypatch):
    serialize = Mock(return_value={})
    monkeypatch.setattr(ActionTiming, "to_dict", serialize)
    brain, _, _, _ = make('click 5 5\ndone "ok"\n')
    result = asyncio.run(brain.run("find the button"))
    assert result.status == "done"
    assert [t.command for t in result.timings] == ["click 5 5", 'done "ok"']
    assert all(t.clocks()["dispatch"] is not None for t in result.timings)
    serialize.assert_not_called()


def test_no_log_releases_consumed_stream_chunks():
    class Chunk(str):
        pass

    brain, provider, _, _ = make("")
    retained = []

    async def stream(*args, **kwargs):
        first = Chunk("click 5 5\n")
        ref = weakref.ref(first)
        yield first
        del first
        yield 'done "o'
        retained.append(ref() is not None)
        yield 'k"'

    provider.stream = stream
    result = asyncio.run(brain.run("find the button"))
    assert result.status == "done" and result.commands == 2
    assert retained == [False]


def test_no_log_releases_the_chunks_passed_to_the_parser(monkeypatch):
    # The guard can replace the provider's raw strings. Track its output too.
    class Chunk(str):
        pass

    refs = []

    class TrackingGuard(loop.StreamGuard):
        def feed(self, chunk):
            text = Chunk(super().feed(chunk))
            refs.append(weakref.ref(text))
            return text

    monkeypatch.setattr(loop, "StreamGuard", TrackingGuard)
    brain, provider, _, _ = make("")
    retained = []

    async def stream(*args, **kwargs):
        yield "click 5 5\n"
        yield 'done "o'
        retained.append(refs[0]() is not None)
        yield 'k"'

    provider.stream = stream
    result = asyncio.run(brain.run("find the button"))
    assert result.status == "done" and result.commands == 2
    assert retained == [False]


def test_recorded_reply_includes_only_text_delivered_once_in_order(tmp_path):
    brain, provider, _, _ = make("")
    brain.telemetry = Telemetry(tmp_path, brain.clock)
    first, last = "click 5 5\n", 'done "ok"\n'

    async def stream(*args, **kwargs):
        yield Delta(last, len(first))
        yield Delta(first, 0)
        yield Delta(first, 0)
        yield Delta(first + last, 0, attempt=1)

    provider.stream = stream
    try:
        result = asyncio.run(brain.run("find the button"))
    finally:
        brain.telemetry.close()
    assert result.status == "done" and result.commands == 2
    reply = next(e for e in read_run(brain.telemetry.path) if e["type"] == "turn_done")
    assert reply["text"] == first + last
    assert (reply["repeated_chunks"], reply["reordered_chunks"], reply["restarts"]) == (1, 1, 1)


def test_log_keeps_full_reply_usage_and_final_timings(tmp_path):
    brain, provider, _, _ = make("")
    brain.telemetry = Telemetry(tmp_path, brain.clock)
    chunks = ["Thinking aloud.\ncl", 'ick 5 5\ndone "ok"', "\nclick 6 6\n"]

    async def stream(*args, **kwargs):
        provider.timing = StreamTiming(request_start=1, first_token_at=1.25, input_tokens=130, output_tokens=12)
        for chunk in chunks:
            yield chunk

    provider.stream = stream
    try:
        result = asyncio.run(brain.run("find the button"))
    finally:
        brain.telemetry.close()
    events = read_run(brain.telemetry.path)
    assert [e["type"] for e in events] == [
        "turn",
        "after_done",
        "turn_done",
        "decision",
        "timing",
        "timing",
        "run_done",
    ]
    reply = events[2]
    assert reply["text"] == "".join(chunks)
    assert reply["commands"] == 2 and reply["prose"] == ["Thinking aloud."]
    assert (reply["ttft_ms"], reply["input_tokens"], reply["output_tokens"]) == (250, 130, 12)
    assert [e["clocks"] for e in events if e["type"] == "timing"] == [t.clocks() for t in result.timings]
