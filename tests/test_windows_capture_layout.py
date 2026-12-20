"""The Windows mss grab refuses a display that moved, changed size or was disconnected.

Fake mss and fake monitor layouts: nothing is captured and nothing is posted.
"""

from __future__ import annotations

import sys
import threading
from contextlib import nullcontext
from types import SimpleNamespace

import mss
import pytest
from mss.screenshot import ScreenShot

from freefall.capture import backends, displays
from freefall.capture.backends import CaptureError, MSSBackend
from freefall.capture.capturer import Capturer
from freefall.capture.ring import FrameRing
from freefall.clock import SessionClock
from freefall.types import DisplayGeometry

PRIMARY = DisplayGeometry(1, 0.0, 0.0, 2560.0, 1440.0, 1.0, is_main=True)
# A monitor to the left of the primary: a negative origin.
LEFT = DisplayGeometry(2, -1920.0, 0.0, 1920.0, 1080.0, 1.0)


@pytest.fixture
def grabs(monkeypatch):
    """Regions mss was asked for; each grab returns black pixels of that size."""
    regions: list[dict] = []

    def grab(region):
        regions.append(dict(region))
        return ScreenShot.from_size(
            bytearray(4 * region["width"] * region["height"]), region["width"], region["height"]
        )

    monkeypatch.setattr(mss, "MSS", lambda: nullcontext(SimpleNamespace(grab=grab)))
    return regions


def backend_with(layout: list[DisplayGeometry]) -> MSSBackend:
    return MSSBackend(live_displays=lambda: list(layout))


def test_an_unchanged_layout_grabs_the_display_at_its_negative_origin(grabs):
    image = backend_with([PRIMARY, LEFT]).grab(LEFT, 960)
    assert grabs == [{"left": -1920, "top": 0, "width": 1920, "height": 1080}]
    assert image.size == (960, 540)


@pytest.mark.parametrize(
    "layout",
    [
        pytest.param([PRIMARY], id="disconnected"),
        pytest.param([PRIMARY, DisplayGeometry(2, 2560.0, 0.0, 1920.0, 1080.0, 1.0)], id="moved-right"),
        pytest.param([PRIMARY, DisplayGeometry(2, -1920.0, -360.0, 1920.0, 1080.0, 1.0)], id="moved-up"),
        pytest.param([PRIMARY, DisplayGeometry(2, -1280.0, 0.0, 1280.0, 720.0, 1.0)], id="new-resolution"),
        # Another monitor now has the old rectangle: still not the display that was picked.
        pytest.param([PRIMARY, DisplayGeometry(3, -1920.0, 0.0, 1920.0, 1080.0, 1.0)], id="other-monitor"),
    ],
)
def test_a_display_that_moved_or_went_away_is_refused_before_mss_reads_it(grabs, layout):
    with pytest.raises(CaptureError, match="display 2 moved, changed size or was disconnected"):
        backend_with(layout).grab(LEFT, 960)
    assert grabs == []


def test_a_change_to_another_monitor_keeps_the_picked_one(grabs):
    primary_resized = DisplayGeometry(1, 0.0, 0.0, 1920.0, 1080.0, 1.0, is_main=True)
    backend_with([primary_resized, LEFT, DisplayGeometry(3, 1920.0, 0.0, 1280.0, 1024.0, 1.0)]).grab(LEFT, 960)
    assert len(grabs) == 1


def test_a_failed_or_empty_enumeration_decides_nothing(grabs):
    def fails():
        raise OSError(0, "EnumDisplayMonitors failed")

    MSSBackend(live_displays=fails).grab(LEFT, 960)
    backend_with([]).grab(LEFT, 960)
    assert len(grabs) == 2


def test_the_layout_is_read_again_before_every_grab(grabs):
    layout = [PRIMARY, LEFT]
    backend = backend_with(layout)
    backend.grab(LEFT, 960)
    layout.remove(LEFT)
    with pytest.raises(CaptureError):
        backend.grab(LEFT, 960)
    layout.append(LEFT)
    backend.grab(LEFT, 960)
    assert len(grabs) == 2


def test_windows_backend_selection_checks_the_live_layout(monkeypatch, grabs):
    layout = [PRIMARY, LEFT]
    monkeypatch.setattr(displays, "list_displays", lambda: list(layout))
    monkeypatch.setattr(sys, "platform", "win32")
    for prefer in ("auto", "mss"):
        backend = backends.make_backend(prefer)
        assert isinstance(backend, MSSBackend)
        backend.grab(LEFT, 960)
        layout.remove(LEFT)
        with pytest.raises(CaptureError):
            backend.grab(LEFT, 960)
        layout.append(LEFT)


def test_without_a_live_layout_mss_grabs_as_before(grabs):
    MSSBackend().grab(DisplayGeometry(2, -1920.0, 0.0, 1920.0, 1080.0, 1.0), 960)
    assert grabs == [{"left": -1920, "top": 0, "width": 1920, "height": 1080}]


def test_the_capture_loop_reports_capture_loss_once_the_display_is_disconnected(grabs):
    layout = [PRIMARY, LEFT]
    lost = threading.Event()
    ring = FrameRing(4)
    capturer = Capturer(backend_with(layout), LEFT, SessionClock(), ring, fps=50, max_edge=64, on_capture_lost=lost.set)
    capturer.start()
    try:
        first = threading.Event()
        for _ in range(500):
            if ring.newest() is not None:
                first.set()
                break
            threading.Event().wait(0.01)
        assert first.is_set(), "no first frame"
        before = len(grabs)
        layout.remove(LEFT)
        assert lost.wait(2.0), "capture loss was not reported"
    finally:
        capturer.stop()
    assert "display 2 moved, changed size or was disconnected" in (capturer.last_error or "")
    # The loop ends at the first refusal. At most one grab was already past its check.
    assert capturer.stats["errors"] == 1
    assert len(grabs) <= before + 1
