"""Offline session queue tests. No client, capture, audio device or provider service."""

import asyncio
import json
import sqlite3
from contextlib import asynccontextmanager, closing
from io import BytesIO

import pytest
from PIL import Image

from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.server.session import HEADER, Session
from freefall.tasks.queue import RequestQueue, follow_up
from test_routines import app, send_plan


def event(kind, **data):
    return json.dumps(dict(type=kind, data=data))


@asynccontextmanager
async def session(monkeypatch, path=":memory:", *, task_ids=None):
    store = sqlite3.connect(path)
    s = Session(
        Config(provider="fake", decider="fake", stt="fake:After that, check calendar"),
        ws=object(),
        task_ids=task_ids,
        queue=RequestQueue(store),
    )
    image = BytesIO()
    Image.new("RGB", (128, 96)).save(image, "JPEG")
    s.media(HEADER.pack(1, 0, 1) + image.getvalue())
    models = []

    def model(*args):
        models.append(FakeProvider(script='done "ok"\n'))
        return models[-1]

    monkeypatch.setattr("freefall.server.session.get_provider", model)

    async def emit(kind, **data):
        if kind == "computer.commands":
            for cmd in data["cmds"]:
                assert cmd["mode"] == "dry-run"
                s.resolve(cmd["cmd_id"], dict(ok=True, at=1))

    s.emit = emit
    try:
        async with asyncio.timeout(5):
            yield s, models
    finally:
        await s.close()
        store.close()


def test_missing_task_cannot_start_a_queued_turn(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, _):
            with pytest.raises(ValueError, match="unknown task"):
                await s.start("check mail", key=999, user=True)
            assert s.job is None and s.current is None
            assert not s.user_tasks and not s.queue.pending()

    asyncio.run(run())


def test_only_explicit_prefixes():
    for text in ("then", "after that ", "thenext", "after thatched", "open then close"):
        assert follow_up(text) is None
    assert follow_up("  THEN: do this") == "do this"


def test_typed_and_transcribed_fifo(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            ready = asyncio.Event()
            s.fresh = lambda *, allow_held=False: ready.wait()
            await s.receive(event("input.text.append", text="check mail", pointer={"x": 1, "y": 2}))
            first = s.job
            await s.receive(event("input.text.append", text="then check news", pointer={"x": 9, "y": 9}))
            await s.listen(b"\x00\x10\x00\xf0" * 24000)
            for text, replay in [("interrupt", False), ("then replay", True)]:
                with pytest.raises(ValueError, match="busy"):
                    await s.receive(event("input.text.append", text=text, replay=replay))
            assert s.request_pointer == {"x": 1, "y": 2}
            assert [r.text for r in s.queue.pending()] == ["check news", "check calendar"]
            assert "check news" not in s.tasks.summary()
            assert len(models) == 1
            ready.set()
            await first
            await s.job
            await s.job
            assert [t.title for t in s.tasks.list("done")] == ["check mail", "check news", "check calendar"]
            assert len(models) == 3 and all(m.calls for m in models)
            assert not s.stopped and not s.queue.pending() and s.request_pointer is None

    asyncio.run(run())


def test_escape_then_restart_needs_resume(monkeypatch, tmp_path):
    async def run():
        path = tmp_path / "tasks.sqlite"
        async with session(monkeypatch, path) as (s, models):
            s.fresh = lambda *, allow_held=False: asyncio.Event().wait()
            await s.start("check mail", user=True)
            await s.start("then check calendar", user=True)
            await s.receive(event("computer.input.nack", scope="escape"))
            assert s.job.cancelled() and s.queue.paused and s.stopped == {1}
            assert len(models) == 1
        async with session(monkeypatch, path) as (s, models):
            assert s.queue.paused and s.job is None
            await s.start("check weather", user=True)
            await s.job
            assert len(models) == 1 and s.queue.paused
            s.resume_queue()
            await s.job
            assert [t.title for t in s.tasks.list("done")] == ["check weather", "check calendar"]
            assert not s.queue.pending()

    asyncio.run(run())


def test_pause_reorder_cancel_and_context_change(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            await s.start("check mail", user=True)
            for item in ("one", "two", "three"):
                await s.start("then " + item, user=True)
            s.queue.paused = True
            await s.job
            a, b, c = s.queue.pending()
            with pytest.raises(ValueError):
                s.queue.reorder([a.id, a.id, b.id])
            s.queue.reorder([c.id, b.id, a.id])
            s.queue.remove(b.id)
            s.target_app = "Different"
            s.resume_queue()
            assert s.queue.paused and len(models) == 1
            assert s.queue.pending() == [c, a]
            s.target_app = None
            s.resume_queue()
            await s.job
            await s.job
            assert [t.title for t in s.tasks.list("done")] == ["check mail", "three", "one"]

    asyncio.run(run())


def test_instant_then_planner(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            await s.start("scroll down", user=True)
            await s.start("then check calendar", user=True)
            assert not models
            await s.job
            await s.job
            assert not s.stopped and len(models) == 1
            assert [t.title for t in s.tasks.list("done")] == ["scroll down", "check calendar"]

    asyncio.run(run())


def test_queued_routine_asks_again_and_denial_pauses_the_queue(monkeypatch, tmp_path):
    async def run(store):
        async with app(tmp_path, monkeypatch, mode="background") as client:
            s = client.session
            s.queue = RequestQueue(store)
            await client.register(send_plan())
            client.approve = None
            await client.receive("input.text.append", text="run weekly report")
            first = s.job
            await asyncio.wait_for(client.blocked.wait(), 2)
            await client.receive("input.text.append", text="then run weekly report")
            await client.receive("input.text.append", text="then check calendar")
            # Approve only the first run. The queued replay must ask for itself.
            client.approve = False
            confirm = client.data("confirm.request")[0]
            await client.receive("confirm.reply", confirm_id=confirm["confirm_id"], approved=True)
            await first
            await s.job
            assert len(client.data("confirm.request")) == 2
            assert client.lines == ["press #3"]
            assert s.stopped == {2} and s.queue.paused
            assert [r.text for r in s.queue.pending()] == ["check calendar"]

    with closing(sqlite3.connect(":memory:")) as store:
        asyncio.run(run(store))


def test_guard_blocks_handoff(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            await s.start("check mail", user=True)
            await s.start("then check calendar", user=True)
            monkeypatch.setattr(s, "guard_tripped", lambda: True)
            await s.job
            assert s.queue.paused and len(models) == 1
            assert [r.text for r in s.queue.pending()] == ["check calendar"]
            with pytest.raises(ValueError):
                s.resume_queue()

    asyncio.run(run())


def test_stop_after_handoff_before_next_planner_runs(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            await s.start("check mail", user=True)
            await s.start("then check calendar", user=True)
            # Stop cancels the next job even if the handoff has already scheduled it.
            await s.job
            await s.stop()
            assert s.queue.paused and s.current is None
            assert len(models) == 2 and not models[1].calls

    asyncio.run(run())


def test_queue_is_opt_in(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            s.queue = None
            await s.start("check mail", user=True)
            with pytest.raises(ValueError, match="busy"):
                await s.start("then check calendar", user=True)
            await s.job
            assert len(models) == 1

    asyncio.run(run())


def test_failed_dequeue_never_runs_request(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            await s.start("check mail", user=True)
            await s.start("then check calendar", user=True)

            def fail(key):
                raise OSError("storage unavailable")

            monkeypatch.setattr(s.queue, "remove", fail)
            await s.job
            await asyncio.gather(s.job, return_exceptions=True)
            assert s.queue.paused and s.current is None
            assert [r.text for r in s.queue.pending()] == ["check calendar"]
            assert not models[1].calls

    asyncio.run(run())


def test_guide_refusal_pauses_following_requests(monkeypatch):
    async def run():
        async with session(monkeypatch) as (s, models):
            s.modes.add("guide")
            s.mode = "guide"
            await s.start("scroll down", user=True)
            await s.start("then check calendar", user=True)
            await s.job
            assert s.stopped == {1} and s.queue.paused and not models
            assert [r.text for r in s.queue.pending()] == ["check calendar"]

    asyncio.run(run())


def test_spoken_follow_ups_keep_the_active_pointer_and_use_shared_task_ids(monkeypatch):
    async def run():
        ids = iter((41, 42, 43))
        async with session(monkeypatch, task_ids=ids.__next__) as (s, models):
            ready = asyncio.Event()
            s.fresh = lambda *, allow_held=False: ready.wait()
            pointer = {"x": 1, "y": 2}
            await s.receive(event("input.text.append", text="check mail", pointer=pointer))
            first = s.job
            s.audio.extend(b"\x00\x10\x00\xf0" * 24000)
            await s.receive(event("input.audio.end", pointer={"x": 9, "y": 9}))
            await s.transcription
            await s.receive(event("input.text.append", text="then check weather", spoken=True))
            assert s.current == 41 and s.request_pointer == pointer
            assert [r.text for r in s.queue.pending()] == ["check calendar", "check weather"]
            ready.set()
            await first
            await s.job
            await s.job
            assert [t.id for t in s.tasks.list("done")] == [41, 42, 43]
            assert len(models) == 3 and s.request_pointer is None

    asyncio.run(run())


@pytest.mark.parametrize("fallback", [False, True])
@pytest.mark.parametrize("opt_in", [False, True])
def test_recording_pointer_survives_the_previous_task_finishing(monkeypatch, opt_in, fallback):
    async def run():
        async with session(monkeypatch) as (s, _):
            if not opt_in:
                s.queue = None
            s.displays = {7: {"width_pt": 64, "height_pt": 48, "origin": [100, 50]}}
            s.ring.newest().meta["display"] = 7
            ready, listening, finish = asyncio.Event(), asyncio.Event(), asyncio.Event()
            s.fresh = lambda *, allow_held=False: ready.wait()
            lines = []
            emit = s.emit

            async def record(kind, **data):
                if kind == "computer.commands":
                    lines.extend(cmd["line"] for cmd in data["cmds"])
                await emit(kind, **data)

            async def transcribe(pcm):
                listening.set()
                await finish.wait()
                if fallback:
                    raise OSError("use app speech")
                return "scroll down"

            s.emit, s.transcribe = record, transcribe
            await s.receive(event("input.text.append", text="scroll up", pointer={"x": 110, "y": 60}))
            first = s.job
            s.audio.extend(b"\x00\x10\x00\xf0" * 24000)
            await s.receive(event("input.audio.end", pointer={"x": 118, "y": 62}))
            await listening.wait()
            ready.set()
            await first
            finish.set()
            await s.transcription
            if fallback:
                await s.receive(event("input.text.append", text="scroll down", spoken=True))
            await s.job
            assert lines[-1] == "scroll 36 24 0 360"
            if opt_in:
                assert lines[0] == "scroll 20 20 0 -360"

    asyncio.run(run())
