"""Keep an instant action paired with the pointer on its own request."""

import asyncio
from types import SimpleNamespace

import pytest

from freefall.server.session import HEADER

from test_server import ack, client, send, until

VOICED = HEADER.pack(2, 0, 1) + b"\x00\x10\x00\xf0" * 40
SILENT = HEADER.pack(2, 0, 1) + b"\x00\x00" * 480
DISPLAY = dict(id=7, width_pt=64, height_pt=48, origin=[100, 50])  # frame 128x96 px, 2 px a point
CENTRE = "scroll 64 48 0 360"


@pytest.mark.parametrize("first", [dict(pointer=dict(x=10, y=20)), {}])
def test_busy_request_cannot_redirect_a_pending_click(monkeypatch, first):
    async def run():
        async with client(displays=[dict(id=7, width_pt=128, height_pt=96, origin=[0, 0])]) as (ws, s):
            # Hold the first click until the second request has been rejected.
            ready = asyncio.Event()

            async def fresh(*, allow_held=False):
                await ready.wait()

            monkeypatch.setattr(s, "fresh", fresh)
            await send(ws, "input.text.append", text="click", **first)
            await send(ws, "input.text.append", text="click", pointer=dict(x=90, y=80))
            await until(ws, "error", code="bad_event")
            ready.set()
            if first:
                c = (await until(ws, "computer.commands"))["cmds"][0]
                assert c["line"] == "click 10 20"
                await ack(ws, c)
            else:
                # The rejected request cannot supply a missing pointer either.
                assert "pointer" in (await until(ws, "error", code="instant"))["message"]
            await asyncio.wait_for(s.job, 1)

    asyncio.run(run())


def test_spoken_click_keeps_its_pointer_during_transcription(monkeypatch):
    async def run():
        started, finish = asyncio.Event(), asyncio.Event()

        async def transcribe(self, pcm, rate):
            started.set()
            await finish.wait()
            return "click"

        monkeypatch.setattr("freefall.audio.stt.FakeSTT.transcribe", transcribe)
        async with client(displays=[dict(id=7, width_pt=64, height_pt=48, origin=[100, 50])]) as (ws, s):
            await ws.send(HEADER.pack(2, 0, 1) + b"\x00\x10\x00\xf0" * 40)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await asyncio.wait_for(started.wait(), 1)
            await send(ws, "input.text.append", text="scroll down", pointer=dict(x=140, y=80))
            scroll = (await until(ws, "computer.commands"))["cmds"][0]
            assert scroll["line"] == "scroll 80 60 0 360"
            await ack(ws, scroll)
            await asyncio.wait_for(s.job, 1)
            finish.set()
            click = (await until(ws, "computer.commands"))["cmds"][0]
            assert click["line"] == "click 20 30"
            assert s.current in s.user_tasks
            await ack(ws, click)
            await asyncio.wait_for(s.job, 1)

    asyncio.run(run())


def test_valid_early_transcript_keeps_the_release_pointer_after_interleaved_text(monkeypatch):
    async def run():
        started, finish = asyncio.Event(), asyncio.Event()

        class SlowEarly:
            def __init__(self, stt, rate):
                self.stats = SimpleNamespace(wait_ms=1.0)

            def feed(self, chunk, audio):
                pass

            async def take(self):
                started.set()
                await finish.wait()
                return "click"

            def cancel(self):
                pass

        monkeypatch.setattr("freefall.server.session.EarlyTranscriber", SlowEarly)
        async with client(displays=[dict(id=7, width_pt=64, height_pt=48, origin=[100, 50])]) as (ws, s):
            s.cfg.stt_early = "on"
            await ws.send(HEADER.pack(2, 0, 1) + b"\x00\x10\x00\xf0" * 40)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await asyncio.wait_for(started.wait(), 1)

            # Typed text arrives while the valid early transcript is still
            # waiting. It must not replace the spoken request's pointer.
            await send(ws, "input.text.append", text="scroll down", pointer=dict(x=140, y=80))
            scroll = (await until(ws, "computer.commands"))["cmds"][0]
            assert scroll["line"] == "scroll 80 60 0 360"
            await ack(ws, scroll)
            await asyncio.wait_for(s.job, 1)

            finish.set()
            click = (await until(ws, "computer.commands"))["cmds"][0]
            assert click["line"] == "click 20 30"
            assert s.current in s.user_tasks
            await ack(ws, click)
            await asyncio.wait_for(s.job, 1)

    asyncio.run(run())


def test_the_apps_spoken_transcript_clicks_at_its_own_release_pointer():
    # The brain could not transcribe; the app sends its on-device transcript
    # (spoken=true). The click lands where the talk keys were released, and
    # the next request without a pointer does not inherit it.
    async def run():
        async with client(displays=[DISPLAY]) as (ws, s):
            s.request_pointer = dict(x=110, y=65)  # from input.audio.end
            await send(ws, "input.text.append", text="click", spoken=True)
            click = (await until(ws, "computer.commands"))["cmds"][0]
            assert click["line"] == "click 20 30" and s.current in s.user_tasks
            await ack(ws, click)
            await asyncio.wait_for(s.job, 1)
            await s.call("run_task", text="scroll down")
            c = (await until(ws, "computer.commands"))["cmds"][0]
            assert c["line"] == CENTRE
            await ack(ws, c)
            await asyncio.wait_for(s.job, 1)

    asyncio.run(run())


def test_run_task_does_not_inherit_a_previous_pointer():
    async def run():
        async with client(displays=[dict(id=7, width_pt=128, height_pt=96, origin=[0, 0])]) as (ws, s):
            await send(ws, "input.text.append", text="scroll down", pointer=dict(x=10, y=20))
            scroll = (await until(ws, "computer.commands"))["cmds"][0]
            assert scroll["line"] == "scroll 10 20 0 360"
            await ack(ws, scroll)
            await asyncio.wait_for(s.job, 1)

            await s.call("run_task", text="click")
            assert "pointer" in (await until(ws, "error", code="instant"))["message"]
            await asyncio.wait_for(s.job, 1)
            await s.call("run_task", text="scroll down")
            centered = (await until(ws, "computer.commands"))["cmds"][0]
            assert centered["line"] == "scroll 64 48 0 360"
            assert s.current not in s.user_tasks
            await ack(ws, centered)
            await asyncio.wait_for(s.job, 1)

            # A control request cannot supply a pointer either.
            await s.call("run_task", text="scroll down", pointer=dict(x=10, y=20))
            centered = (await until(ws, "computer.commands"))["cmds"][0]
            assert centered["line"] == "scroll 64 48 0 360"
            await ack(ws, centered)
            await asyncio.wait_for(s.job, 1)

    asyncio.run(run())


def _blocking_stt(monkeypatch, said="click"):
    started, finish = asyncio.Event(), asyncio.Event()

    async def transcribe(self, pcm, rate):
        started.set()
        await finish.wait()
        return said

    monkeypatch.setattr("freefall.audio.stt.FakeSTT.transcribe", transcribe)
    return started, finish


def test_run_task_while_speech_transcribes_scrolls_at_centre(monkeypatch):
    """A Control run_task carries no pointer: the spoken request's release
    pointer, still waiting for its transcript, must not become its pointer."""

    async def run():
        started, finish = _blocking_stt(monkeypatch)
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(VOICED)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await asyncio.wait_for(started.wait(), 1)
            await s.call("run_task", text="scroll down")
            c = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, c)
            await asyncio.wait_for(s.job, 1)
            finish.set()
            click = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, click)
            await asyncio.wait_for(s.job, 1)
            assert (c["line"], click["line"]) == (CENTRE, "click 20 30")

    asyncio.run(run())


def test_run_task_click_while_speech_transcribes_asks_for_a_pointer(monkeypatch):
    """A Control "click" must never land at the user's talk-key release point."""

    async def run():
        started, finish = _blocking_stt(monkeypatch, said="scroll down")
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(VOICED)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await asyncio.wait_for(started.wait(), 1)
            await s.call("run_task", text="click")
            got = await asyncio.wait_for(_next_of(ws, ("computer.commands", "error")), 2)
            if got["type"] == "computer.commands":
                await ack(ws, got["cmds"][0])
            await asyncio.wait_for(s.job, 1)
            finish.set()
            assert got["type"] == "error" and "pointer" in got["message"], got

    asyncio.run(run())


def test_run_task_after_a_silent_release_scrolls_at_centre():
    """A release that started nothing (no speech heard) leaves no pointer
    for the next request that carries none."""

    async def run():
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(SILENT)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await until(ws, "error", code="audio")
            await asyncio.wait_for(s.transcription, 1)
            await s.call("run_task", text="scroll down")
            c = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, c)
            await asyncio.wait_for(s.job, 1)
            assert c["line"] == CENTRE

    asyncio.run(run())


def test_live_delegate_after_a_silent_release_scrolls_at_centre():
    """The live model's delegate starts with user=False and no pointer."""

    async def run():
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(SILENT)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await until(ws, "error", code="audio")
            await asyncio.wait_for(s.transcription, 1)
            await s.start("scroll down", user=False)  # the call live/agent.py tool_task makes
            c = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, c)
            await asyncio.wait_for(s.job, 1)
            assert c["line"] == CENTRE

    asyncio.run(run())


def test_control_typed_text_after_a_silent_release_has_no_pointer():
    """Control: typed text always sets its own pointer (none here)."""

    async def run():
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(SILENT)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await until(ws, "error", code="audio")
            await asyncio.wait_for(s.transcription, 1)
            await send(ws, "input.text.append", text="scroll down")
            c = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, c)
            await asyncio.wait_for(s.job, 1)
            assert c["line"] == CENTRE

    asyncio.run(run())


def test_control_busy_spoken_release_does_not_move_the_running_click(monkeypatch):
    """Control: a second release while the first transcribes is refused
    (audio_busy) and cannot change the first request's pointer."""

    async def run():
        started, finish = _blocking_stt(monkeypatch)
        async with client(displays=[DISPLAY]) as (ws, s):
            await ws.send(VOICED)
            await send(ws, "input.audio.end", pointer=dict(x=110, y=65))
            await asyncio.wait_for(started.wait(), 1)
            await ws.send(VOICED)
            await send(ws, "input.audio.end", pointer=dict(x=150, y=90))
            await until(ws, "error", code="audio_busy")
            finish.set()
            click = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, click)
            await asyncio.wait_for(s.job, 1)
            assert click["line"] == "click 20 30"

    asyncio.run(run())


async def _next_of(ws, kinds):
    import json

    while True:
        raw = await ws.recv()
        if isinstance(raw, bytes):
            continue
        m = json.loads(raw)
        if m.get("type") in kinds:
            return dict(m["data"], type=m["type"])
