"""A pointer line uses the display as its frame saw it. If that display was
unplugged, moved, made primary or set to another resolution or rotation before
the line is sent, Windows puts the old point on another screen or the wrong
spot. The executor refuses the line and lets a held button go in place instead
of dragging it back there (act/executor.py). Invented monitor lists and a
recording backend only."""

import asyncio

import pytest

from freefall.act.executor import Executor
from freefall.act.quartz import DryRunBackend
from freefall.clock import SessionClock
from freefall.commands import parse_line
from freefall.types import DisplayGeometry, Frame

W, H = 1920, 1080
PRIMARY = DisplayGeometry(1, 0.0, 0.0, float(W), float(H), 1.0, True)
SECOND = DisplayGeometry(2, float(-W), 0.0, float(W), float(H), 1.0)  # left of the primary
FRAME = Frame(b"", 1280, 720, 0.0, seq=1, display=SECOND)

CHANGED = {
    "unplugged": [PRIMARY],
    "moved to the right": [PRIMARY, DisplayGeometry(2, float(W), 0.0, float(W), float(H), 1.0)],
    "made primary": [
        DisplayGeometry(2, 0.0, 0.0, float(W), float(H), 1.0, True),
        DisplayGeometry(1, float(W), 0.0, float(W), float(H), 1.0),
    ],
    "new resolution": [PRIMARY, DisplayGeometry(2, -1280.0, 0.0, 1280.0, 720.0, 1.0)],
    "rotated": [PRIMARY, DisplayGeometry(2, float(-H), 0.0, float(H), float(W), 1.0)],
}


def executor(layout):
    backend = DryRunBackend()
    ex = Executor(backend, SessionClock(), live=True)
    ex.live_displays = lambda: layout["now"]
    return ex, backend


def run(ex, *lines, frame=FRAME):
    async def go():
        return [await ex.execute(parse_line(line), frame) for line in lines]

    return asyncio.run(go())


def events(backend, start=0):
    return [(e.kind, e.x, e.y) for e in backend.posted[start:]]


def test_a_steady_layout_acts_and_drags_back_as_before():
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    results = run(ex, "move 640 360", "hold mouse", "move 200 360")
    assert all(r.error is None for r in results)
    n = len(backend.posted)
    ex.release_all()
    assert [k for k, *_ in events(backend, n)] == ["mouse_drag", "mouse_up"]
    assert events(backend, n)[0][1:] == ex.pointer  # back where the button went down


@pytest.mark.parametrize("change", CHANGED)
def test_a_line_from_before_the_change_is_refused(change):
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    run(ex, "hold shift")
    layout["now"] = CHANGED[change]
    [res] = run(ex, "click 640 360")
    assert res.error and "moved, changed size or was disconnected" in res.error
    assert not res.injected and res.events == []
    # Nothing pointed anywhere; the held key was let go, as for any failed line.
    assert events(backend) == [("key_down", None, None), ("key_up", None, None)]


@pytest.mark.parametrize("change", CHANGED)
def test_a_held_button_is_let_go_in_place_not_dragged_to_the_old_point(change):
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    run(ex, "move 640 360", "hold mouse", "move 200 360")
    n = len(backend.posted)
    layout["now"] = CHANGED[change]
    ex.release_all()  # capture loss, Esc twice or the end of the run
    assert events(backend, n) == [("mouse_up", None, None)]
    assert ex.held.button is None
    ex.release_all()
    assert len(backend.posted) == n + 1  # let go once


def test_a_refused_drag_lets_the_button_go_in_place_once():
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    run(ex, "move 640 360", "hold mouse")
    n = len(backend.posted)
    layout["now"] = CHANGED["moved to the right"]
    [res] = run(ex, "move 200 360")
    assert res.error
    assert events(backend, n) == [("mouse_up", None, None)]


def test_another_display_changing_does_not_matter():
    bigger_primary = DisplayGeometry(1, 0.0, 0.0, 2560.0, 1440.0, 1.0, True)
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    run(ex, "move 640 360", "hold mouse")
    layout["now"] = [bigger_primary, SECOND]
    [res] = run(ex, "move 200 360")
    assert res.error is None
    n = len(backend.posted)
    ex.release_all()
    assert [k for k, *_ in events(backend, n)] == ["mouse_drag", "mouse_up"]


@pytest.mark.parametrize(
    "live", [[], OSError("EnumDisplayMonitors failed"), RuntimeError("monitor list incomplete")], ids=str
)
def test_a_monitor_list_that_cannot_confirm_the_display_refuses(live):
    def displays():
        if isinstance(live, Exception):
            raise live
        return live

    backend = DryRunBackend()
    ex = Executor(backend, SessionClock(), live=True)
    ex.live_displays = displays
    [res] = run(ex, "click 640 360")
    assert res.error and backend.posted == []
    run_ok = Executor(DryRunBackend(), SessionClock(), live=True)
    run_ok.live_displays = lambda: [PRIMARY, SECOND]
    run(run_ok, "move 640 360", "hold mouse")
    run_ok.live_displays = displays
    run_ok.release_all()
    assert [(e.kind, e.x) for e in run_ok.backend.posted[-1:]] == [("mouse_up", None)]  # in place


def test_keys_and_cursor_lines_are_not_checked():
    layout = {"now": [PRIMARY, SECOND]}
    ex, backend = executor(layout)
    layout["now"] = CHANGED["unplugged"]
    results = run(ex, "press return", 'type "hi"', "hold mouse", "release mouse")
    assert all(r.error is None for r in results)


def test_without_a_monitor_list_nothing_changes():
    # Dry-run, other platforms and tests: live_displays stays None.
    backend = DryRunBackend()
    ex = Executor(backend, SessionClock())
    run(ex, "move 640 360", "hold mouse", "move 200 360")
    n = len(backend.posted)
    ex.release_all()
    assert [k for k, *_ in events(backend, n)] == ["mouse_drag", "mouse_up"]
