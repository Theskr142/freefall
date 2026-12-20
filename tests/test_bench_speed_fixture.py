"""The speed benchmark's simulated app shows what a real app would.

After an action the brain waits until a frame shows the screen reacting, for
up to app_response_timeout_s (1.5 s), and the benchmark's "done" clock
includes that wait. So the simulated app has to draw every change it reports,
and a frame has to show the change when the app repaints, not before.
"""

from __future__ import annotations

import asyncio
import importlib.util
import os
import socket
import sys
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace

import pytest
from PIL import Image, ImageChops

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "bench_speed.py"
pytestmark = pytest.mark.skipif(not SCRIPT.exists(), reason="needs scripts/bench_speed.py")


@pytest.fixture
def bench():
    sys.path.insert(0, str(SCRIPT.parent))
    spec = importlib.util.spec_from_file_location("bench_speed_fixture", SCRIPT)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["bench_speed_fixture"] = mod  # its dataclasses look themselves up there
    spec.loader.exec_module(mod)
    yield mod
    sys.modules.pop("bench_speed_fixture", None)
    sys.path.remove(str(SCRIPT.parent))


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.mark.parametrize("line", ["press cmd+f", "scroll 436 288 0 400", "click 734 144", 'type #1 "Jev"'])
def test_a_change_the_app_reports_is_drawn_when_it_repaints(bench, line):
    """The frame sent after a change names the top half as the changed area.
    A frame captured before the app repaints (the 1 s heartbeat can fall
    there) still shows the old picture."""
    fx = bench.BenchFixture()
    old = fx.render()
    assert fx.apply(line), line
    assert fx.render() == old, f"{line}: drawn before the app repainted"
    fx.redraw()
    new = fx.render()
    assert new != old, f"{line}: reported as a change, never drawn"
    before, after = (Image.open(BytesIO(jpeg)).convert("RGB") for jpeg in (old, new))
    box = ImageChops.difference(before, after).getbbox()
    assert box is not None and box[3] <= bench.H // 2, (line, box)


def test_find_is_not_held_for_the_app_response_timeout(bench, tmp_path, monkeypatch):
    """Opening the find bar changes the screen, so the brain sees the app
    react and moves on. Undrawn, every run waited out the 1.5 s for a frame
    that never came, and "done" read that much too long."""
    # The bench drops API keys and sets the fake provider's timings for its
    # process: give it a copy so the rest of the suite sees the old values.
    monkeypatch.setattr(os, "environ", os.environ.copy())
    from freefall.server import dispatch, session

    monkeypatch.setattr(dispatch, "SCRIPTED_VENDORS", set(dispatch.SCRIPTED_VENDORS))
    monkeypatch.setattr(session, "make_stt", session.make_stt)
    args = SimpleNamespace(
        runs=1,
        scenario="find",
        label="fixture",
        seed=1,
        port=free_port(),
        endpoint="vad",
        stt_ms=10,
        ttft_ms=50,
        decide_ms=10,
        jitter=0.1,
        exec_ms=5,
        render_ms=20,
        ax_ms=10,
        timeout=20,
        scratch=str(tmp_path),
        planner="fake",
        codex_start_ms=0,
        busy_screen=False,
        busy_ms=250,
    )
    (run,) = asyncio.run(bench.main_async(args))["find"]
    assert run["ok"] and run["action_ms"] is not None, run
    assert run["done_ms"] - run["action_ms"] < 1000, run
