"""Drive the CLI monitor with synthetic events. No hooks, desktop or live input."""

import asyncio
from types import SimpleNamespace

import pytest

from freefall import cli, providers
from freefall.act import backend
from freefall.act.interrupt import ESC_KEYCODE, UserInputMonitor
from freefall.act.quartz import DryRunBackend
from freefall.capture import backends, displays
from freefall.capture.capturer import Capturer
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.telemetry import read_run
from freefall.types import DisplayGeometry, Frame


STARTUP_S = 10  # CLI startup before the planner stalls; generous for hosted runners


@pytest.mark.parametrize(
    "stage", ["first token", "holding shift", "dragging", "monitor lost", "single Esc", "capture loss at EOF"]
)
def test_stop_stalled_planner(monkeypatch, tmp_path, capsys, stage):
    async def run():
        stalled = asyncio.Event()
        resume = asyncio.Event()
        closed = asyncio.Event()
        at_close = []
        monitors = []
        captures = []
        provider = FakeProvider()
        recorder = DryRunBackend()
        display = DisplayGeometry(1, 0, 0, 640, 480)

        def start(monitor):
            monitors.append(monitor)
            return monitor

        def start_capture(capturer):
            captures.append(capturer)
            capturer.ring.push(Frame(b"test", 640, 480, 0, display=display))

        async def stream(*args, **kwargs):
            try:
                if stage in {"holding shift", "monitor lost"}:
                    yield "hold shift\n"
                    while not recorder.posted:
                        await asyncio.sleep(0)
                elif stage == "dragging":
                    yield "move 10 10\nhold mouse\nmove 80 50\n"
                    while len(recorder.posted) < 3:
                        await asyncio.sleep(0)
                stalled.set()
                if stage == "capture loss at EOF":
                    # Some providers finish normally when their stream is cancelled.
                    try:
                        await resume.wait()
                    except asyncio.CancelledError:
                        pass
                    return
                await resume.wait()
                yield 'say "Which row?"\n'
            finally:
                at_close.extend(e.kind for e in recorder.posted)
                closed.set()

        provider.stream = stream
        monkeypatch.setattr(providers, "get_provider", lambda *_: provider)
        monkeypatch.setattr(UserInputMonitor, "start", start)
        monkeypatch.setattr(UserInputMonitor, "stop", lambda monitor: monitors.remove(monitor))
        monkeypatch.setattr(displays, "pick_display", lambda *_: display)
        monkeypatch.setattr(displays, "cursor_position", lambda: (10, 10))
        monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="test"))
        monkeypatch.setattr(Capturer, "start", start_capture)
        monkeypatch.setattr(backend, "make_input_backend", lambda _: recorder)
        args = cli.build_parser().parse_args(["run", "--text", "extend selection"])
        cfg = Config(provider="fake:demo", decider="local", data_dir=str(tmp_path), runs_dir=str(tmp_path))
        job = asyncio.create_task(cli._run_async(args, cfg))
        try:
            # This first wait covers all of the CLI's startup (config, the local
            # decider, capture and monitor setup), which can take seconds on a
            # loaded runner. The 1 s waits below time the stop itself.
            await asyncio.wait_for(stalled.wait(), STARTUP_S)
            (monitor,) = monitors
            monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=1.0)
            await asyncio.sleep(0)
            assert not job.done() and not closed.is_set()
            if stage == "single Esc":
                resume.set()
                assert await asyncio.wait_for(job, 1) == 0
                assert "result: asked" in capsys.readouterr().out
            else:
                if stage == "capture loss at EOF":
                    captures[0].on_capture_lost()
                    asyncio.get_running_loop().call_later(0.1, resume.set)
                elif stage == "monitor lost":
                    # The monitor thread can stop the run without an Esc callback.
                    await asyncio.to_thread(monitor.killswitch.trigger, "input monitor stopped")
                else:
                    monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=1.2)
                assert await asyncio.wait_for(job, 1) == 1
                output = capsys.readouterr().out
                assert "result: stopped" in output and monitor.killswitch.reason in output
                events = read_run(next(tmp_path.glob("*.jsonl")))
                assert [e["status"] for e in events if e["type"] == "run_done"] == ["stopped"]
                # The turn counts even when it is cancelled before its first line.
                assert "result: stopped after 1 turn(s)" in output
                assert next(e["turns"] for e in events if e["type"] == "run_done") == 1
                if stage in {"first token", "capture loss at EOF"}:
                    assert "after 1 turn(s), 0 command(s)" in output
            assert closed.is_set() and not monitors
            if stage == "dragging":
                assert at_close == ["mouse_move", "mouse_down", "mouse_drag", "mouse_drag", "mouse_up"]
                start = recorder.posted[0]
                back, release = recorder.posted[-2:]
                assert (back.x, back.y) == (release.x, release.y) == (start.x, start.y)
            else:
                expected = (
                    [("key_down", "shift"), ("key_up", "shift")] if stage in {"holding shift", "monitor lost"} else []
                )
                assert [(e.kind, e.key) for e in recorder.posted] == expected
            assert at_close == [e.kind for e in recorder.posted]
        finally:
            job.cancel()
            await asyncio.gather(job, return_exceptions=True)

    asyncio.run(run())


def test_caller_cancellation_still_cancels_the_planner():
    async def run():
        started, closed = asyncio.Event(), asyncio.Event()

        async def plan(task):
            try:
                started.set()
                await asyncio.Event().wait()
            finally:
                closed.set()

        brain = SimpleNamespace(run=plan, killswitch=SimpleNamespace(stopped=False))
        job = asyncio.create_task(cli._run_planner(brain, "test", asyncio.Event()))
        await asyncio.wait_for(started.wait(), 1)
        job.cancel()
        with pytest.raises(asyncio.CancelledError):
            await job
        assert closed.is_set()

    asyncio.run(run())
