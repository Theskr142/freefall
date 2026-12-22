"""Check the benchmark client's sample clock without wall-clock tolerances."""

import asyncio
import json
import random
import sys
from contextlib import asynccontextmanager
from types import SimpleNamespace

import pytest

import test_bench_speed

pytestmark = test_bench_speed.pytestmark
bench = test_bench_speed.bench


async def trace(bench, monkeypatch, spec, end_after=None):
    """100 ms of speech in a 110 ms file. The server answers any submitted audio."""
    from websockets.asyncio import client

    now = 0.0
    packets = []
    submitted = []
    finished = asyncio.Event()
    sc = bench.SCENARIOS["answer"]

    async def sleep(delay):
        nonlocal now
        if delay == 1.0:  # park the unrelated heartbeat
            await asyncio.Future()
        now += delay

    class Wire:
        async def send(self, raw):
            if isinstance(raw, bytes):
                kind, stamp, seq = bench.HEADER.unpack_from(raw)
                if kind == 2:
                    packets.append((seq, stamp, (len(raw) - bench.HEADER.size) // 2))
            elif json.loads(raw)["type"] == "input.audio.end":
                submitted.append(now)
                finished.set()

        async def close(self):
            finished.set()

        async def __aiter__(self):
            yield json.dumps({"type": "session.created", "data": {}})
            await finished.wait()
            if submitted:
                yield json.dumps({"type": "say", "data": {"text": "No search yet"}})
                yield json.dumps({"type": "task.updated", "data": {"state": "done", "title": sc.transcript}})

    @asynccontextmanager
    async def connect(*args, **kwargs):
        yield Wire()

    monkeypatch.setattr(client, "connect", connect)
    monkeypatch.setattr(bench, "time", SimpleNamespace(monotonic=lambda: now, perf_counter=lambda: now))
    monkeypatch.setattr(bench.asyncio, "sleep", sleep)
    if spec == "vad":
        monkeypatch.setattr(bench, "make_endpointer", lambda _: lambda chunk: len(packets) == end_after)
    args = SimpleNamespace(endpoint=spec, ax_ms=0, timeout=2, busy_screen=False)
    pcm = b"\0\x20" * 2640
    run = await bench.one_run(0, sc, pcm, 0.1, args, random.Random(1))
    return run, packets, submitted


@pytest.mark.parametrize("delay", [0, 5, 10, 27, 250])
def test_release_sends_only_captured_samples(bench, monkeypatch, delay):
    run, packets, submitted = asyncio.run(trace(bench, monkeypatch, f"release:{delay}"))
    assert run["ok"]
    sent = 0
    for i, (seq, stamp, count) in enumerate(packets, 1):
        sent += count
        assert seq == i
        assert stamp == pytest.approx(0.3 + sent / bench.RATE)
    assert sent == (100 + delay) * 24
    assert submitted == pytest.approx([0.4 + delay / 1000])
    assert run["endpoint_ms"] == run["feedback_ms"] == run["answer_ms"] == run["done_ms"] == delay


@pytest.mark.parametrize("at,state", [(1, "cut_off"), (None, "no_end")])
def test_invalid_endpoint_cannot_get_a_scripted_success(bench, monkeypatch, at, state):
    run, _, submitted = asyncio.run(trace(bench, monkeypatch, "vad", at))
    assert not submitted
    assert run["state"] == state and not run["ok"]
    assert run["endpoint_ms"] is run["answer_ms"] is run["done_ms"] is None


def test_vad_counts_the_short_final_packet_and_the_noise_tail(bench, monkeypatch):
    run, packets, _ = asyncio.run(trace(bench, monkeypatch, "vad", 4))
    assert [count for _, _, count in packets] == [960, 960, 720, 960]
    assert run["ok"] and run["endpoint_ms"] == 50


@pytest.mark.parametrize("value", ["-1", "nan", "inf", "bad"])
def test_invalid_release_is_rejected_before_starting_the_client(bench, monkeypatch, tmp_path, value):
    monkeypatch.setattr(sys, "argv", ["bench_speed", "--endpoint", f"release:{value}", "--scratch", str(tmp_path)])
    monkeypatch.setattr(bench, "main_async", lambda args: pytest.fail("started a benchmark with an invalid delay"))
    with pytest.raises(SystemExit) as exc:
        bench.main()
    assert exc.value.code == 2
