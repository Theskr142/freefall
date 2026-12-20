import asyncio

import pytest

from freefall.act.events import HeldState, plan_events, release_all
from freefall.act.executor import Executor
from freefall.act.mapping import Mapping
from freefall.act.quartz import DryRunBackend
from freefall.clock import SessionClock
from freefall.commands import Command, Rejected, parse_line
from freefall.decide.fake import FakeDecider
from freefall.providers.gemini_computer_use import action_to_lines
from freefall.safety.gate import SafetyGate
from freefall.types import Frame
from brain_host import as_brain_host


@pytest.fixture(autouse=True)
def _mac_brain(monkeypatch):
    # The gates in this file name macOS: the brain reads key names like a Mac
    # on every runner (tests/conftest.py).
    as_brain_host(monkeypatch, "macos")


M = Mapping(1280, 800, 0, 0, 1440, 900)


def test_gemini_mouse_down_up_map_to_hold_release():
    assert action_to_lines("mouse_down", {"x": 500, "y": 500}, width=1280, height=800) == [
        "move 640 400",
        "hold mouse left",
    ]
    assert action_to_lines("mouse_up", {"x": 500, "y": 500}, width=1280, height=800) == [
        "move 640 400",
        "release mouse",
    ]
    assert action_to_lines("mouse_up", {}, width=1280, height=800) == ["release mouse"]
    for line in ("move 640 400", "hold mouse left", "release mouse"):
        assert isinstance(parse_line(line, width=1280, height=800), Command)


def test_mouse_hold_drag_release_events():
    held = HeldState()
    assert plan_events(parse_line("hold mouse"), M, held)[0].kind == "mouse_down"
    assert held.describe() == "mouse:left"
    assert plan_events(parse_line("hold mouse"), M, held) == []
    assert plan_events(parse_line("move 100 100"), M, held)[0].kind == "mouse_drag"
    up = plan_events(parse_line("release mouse"), M, held)
    assert up[0].kind == "mouse_up" and "cursor" in up[0].describe()
    assert plan_events(parse_line("move 100 100"), M, held)[0].kind == "mouse_move"
    plan_events(parse_line("hold mouse right"), M, held)
    assert [e.kind for e in release_all(held)] == ["mouse_up"]
    assert isinstance(parse_line("hold mouse sideways"), Rejected)


@pytest.mark.parametrize("gesture", ["click 5 5", "click 5 5 right", "double 5 5", "drag 1 1 5 5", "hold mouse left"])
def test_conflicting_gesture_cannot_lose_a_held_button(gesture):
    async def run():
        backend = DryRunBackend()
        executor = Executor(backend, SessionClock())
        frame = Frame(b"", 100, 100, 0.0)
        await executor.execute(parse_line("hold mouse right"), frame)
        result = await executor.execute(parse_line(gesture), frame)
        assert result.error and "release mouse" in result.error
        assert executor.held.button == "right"
        executor.release_all()
        assert [(e.kind, e.button) for e in backend.posted] == [
            ("mouse_down", "right"),
            ("mouse_up", "right"),
        ]

    asyncio.run(run())


def test_stop_after_a_conflict_releases_once_at_the_original_press():
    async def run():
        backend = DryRunBackend()
        executor = Executor(backend, SessionClock())
        frame = Frame(b"", 100, 100, 0.0)
        for line in ("move 10 20", "hold mouse middle", "move 40 50"):
            assert not (await executor.execute(parse_line(line), frame)).error
        start, _, moved = backend.posted
        assert (start.x, start.y) != (moved.x, moved.y)
        await executor.execute(parse_line("click 60 70"), frame)
        executor.killswitch.trigger("stop")
        executor.release_all()
        executor.release_all()
        assert [(e.kind, e.button, e.x, e.y) for e in backend.posted[3:]] == [
            ("mouse_drag", "middle", start.x, start.y),
            ("mouse_up", "middle", start.x, start.y),
        ]

    asyncio.run(run())


def test_held_button_still_drags_until_release_then_clicks_normally():
    held = HeldState()
    plan_events(parse_line("hold mouse middle"), M, held)
    assert not plan_events(parse_line("hold mouse middle"), M, held)
    (move,) = plan_events(parse_line("move 5 5"), M, held)
    assert (move.kind, move.button) == ("mouse_drag", "middle")
    (up,) = plan_events(parse_line("release mouse"), M, held)
    assert (up.kind, up.button) == ("mouse_up", "middle")
    click = plan_events(parse_line("click 5 5"), M, held)
    assert [e.kind for e in click] == ["mouse_move", "mouse_down", "mouse_up"]


def test_mouse_hold_is_risk_checked():
    d = FakeDecider({"risk": 0})
    asyncio.run(SafetyGate(d, platform="macos").check(parse_line("hold mouse")))
    assert d.calls and d.calls[0]["questions"] == ["risk"]


def test_gemini_vendors_registered(monkeypatch):
    from freefall.config import Config
    from freefall.providers import get_provider

    monkeypatch.setenv("GEMINI_API_KEY", "g")
    assert "gemini" in get_provider("gemini-live:gemini-4-live", Config()).name
    assert "gemini" in get_provider("gemini-computer-use:gemini-3.5-flash-lite", Config()).name
