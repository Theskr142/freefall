"""A screen grab that never returns counts as lost capture, like one that fails.

mss has no timeout of its own: a stalled grab used to leave the last frame
standing in for the screen. A held key stayed down and the planner clicked on
that old frame. Generated frames, a fake provider and a recording backend only.
"""

import asyncio
import threading
import time
from types import SimpleNamespace

from PIL import Image

from freefall import cli, providers
from freefall.act import backend
from freefall.act.quartz import DryRunBackend
from freefall.capture import backends, capturer, displays
from freefall.capture.capturer import Capturer
from freefall.clock import SessionClock
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.telemetry import read_run
from freefall.types import DisplayGeometry

DISPLAY = DisplayGeometry(1, 0, 0, 64, 48)


def image():
    return Image.new("RGB", (64, 48))


def test_a_stalled_grab_stops_the_run_and_releases_held_input(monkeypatch, tmp_path, capsys):
    monkeypatch.setattr(capturer, "GRAB_STALL_S", 0.3, raising=False)
    provider = FakeProvider()
    turns = []
    held = threading.Event()
    released = threading.Event()

    class Recorder(DryRunBackend):
        def post(self, event):
            super().post(event)
            if event.kind == "key_down":
                held.set()
            elif event.kind == "key_up":
                released.set()

    recorder = Recorder()

    def grab(*_):
        if held.is_set():
            released.wait(10)  # stalled: neither returns nor raises until the key is let go
        return image()

    async def stream(*args, images, **kwargs):
        turns.append(images[-1].seq)
        yield "hold shift\n"
        # Give the stalled capture time to be noticed, then try the stale click.
        deadline = time.monotonic() + 3
        while not released.is_set() and time.monotonic() < deadline:
            await asyncio.sleep(0.005)
        yield 'click 10 10\ndone "ok"\n'

    provider.stream = stream
    monkeypatch.setattr(providers, "get_provider", lambda *_: provider)
    monkeypatch.setattr(backend, "make_input_backend", lambda live: recorder)
    monkeypatch.setattr(displays, "pick_display", lambda _: DISPLAY)
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="fake", grab=grab))
    cfg = Config(provider="fake:demo", decider="local", fps=100, runs_dir=str(tmp_path), data_dir=str(tmp_path))
    cfg.heartbeat_s = cfg.max_seconds  # one frame for the only turn, as in test_cli_capture_loss
    monkeypatch.setattr(cli, "load_config", lambda *_: cfg)
    try:
        rc = cli.main(["run", "--text", "test", "--no-tap"])
    finally:
        released.set()
    output = capsys.readouterr().out
    assert turns == [1]
    assert rc == 1 and "screen capture failed" in output
    # Shift was let go and the click on the stale frame never went out.
    assert [(e.kind, e.key) for e in recorder.posted] == [("key_down", "shift"), ("key_up", "shift")]
    log = read_run(next(tmp_path.glob("*.jsonl")))
    assert [e["status"] for e in log if e["type"] == "run_done"] == ["stopped"]


def run_capturer(grab, *, on_capture_lost=None, fps=50):
    fake = SimpleNamespace(name="fake", grab=grab)
    c = Capturer(fake, DISPLAY, SessionClock(), fps=fps, on_capture_lost=on_capture_lost)
    return c.start()


def test_a_stall_after_a_frame_is_reported_once_and_ends_capture(monkeypatch):
    monkeypatch.setattr(capturer, "GRAB_STALL_S", 0.2, raising=False)
    lost = []
    reported = threading.Event()
    unblock = threading.Event()
    grabs = 0

    def grab(*_):
        nonlocal grabs
        grabs += 1
        if grabs > 1:
            unblock.wait(10)
            raise OSError("display lost")  # the stalled grab fails late: still one report
        return image()

    def on_lost():
        lost.append(time.monotonic())
        reported.set()

    c = run_capturer(grab, on_capture_lost=on_lost)
    try:
        assert reported.wait(5)
        assert "stalled" in c.last_error
        unblock.set()
        c._thread.join(5)
        assert not c._thread.is_alive()  # the capture loop ended
        time.sleep(0.3)
        assert len(lost) == 1 and grabs == 2
        assert len(c.ring.latest(10)) == 1
    finally:
        unblock.set()
        c.stop()


def test_a_slow_grab_inside_the_bound_is_not_a_stall(monkeypatch):
    monkeypatch.setattr(capturer, "GRAB_STALL_S", 2.0, raising=False)
    lost = []
    grabs = 0

    def grab(*_):
        nonlocal grabs
        grabs += 1
        time.sleep(0.05)  # slower than the 50 fps period, far inside the bound
        return image()

    c = run_capturer(grab, on_capture_lost=lambda: lost.append(1))
    try:
        time.sleep(0.8)
        assert not lost and c.stats["errors"] == 0 and grabs > 3
        assert c._thread.is_alive()
    finally:
        c.stop()


def test_a_stall_before_the_first_frame_is_left_to_the_first_frame_wait(monkeypatch):
    # The planner waits for its first frame with its own timeout and reports
    # "no frames captured". Nothing stale exists to act on.
    monkeypatch.setattr(capturer, "GRAB_STALL_S", 0.1, raising=False)
    lost = []
    unblock = threading.Event()

    def grab(*_):
        unblock.wait(10)
        return image()

    c = run_capturer(grab, on_capture_lost=lambda: lost.append(1))
    try:
        time.sleep(0.6)
        assert not lost and c.ring.newest() is None and c.stats["errors"] == 0
    finally:
        unblock.set()
        c.stop()


def test_without_a_loss_callback_no_watchdog_runs(monkeypatch):
    # The Hub's own capture has no loss callback: a stall there changes nothing.
    monkeypatch.setattr(capturer, "GRAB_STALL_S", 0.1, raising=False)
    unblock = threading.Event()
    grabs = 0

    def grab(*_):
        nonlocal grabs
        grabs += 1
        if grabs > 1:
            unblock.wait(10)
        return image()

    def watchers():
        return sum(t.name == "freefall-capture-watch" for t in threading.enumerate())

    before = watchers()  # an earlier test's watchdog may still be winding down
    c = run_capturer(grab)
    try:
        time.sleep(0.5)
        assert watchers() <= before
        assert c.stats["errors"] == 0 and c.last_error is None and c._thread.is_alive()
    finally:
        unblock.set()
        c.stop()
