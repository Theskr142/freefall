"""Regression tests for stale Live find references."""

from __future__ import annotations

import asyncio
from contextlib import contextmanager

from freefall.live.agent import LiveAgent
from freefall.live.resolve import Found
from freefall.types import Frame


WIDTH = 200
HEIGHT = 100


class FakeRing:
    def __init__(self) -> None:
        self.frames: list[Frame] = []
        self.seq = 0
        self.changes = 0

    def push(self, frame: Frame) -> Frame:
        self.seq += 1
        frame.seq = self.seq
        if frame.changed:
            self.changes += 1
        self.frames.append(frame)
        return frame

    def newest(self) -> Frame | None:
        return self.frames[-1] if self.frames else None


class FakeClock:
    def now(self) -> float:
        return 0.0


class FakeSession:
    def __init__(self) -> None:
        self.ring = FakeRing()
        self.clock = FakeClock()
        self.acts: list[list[str]] = []

    async def emit(self, *_args, **_kwargs) -> None:
        return None

    @contextmanager
    def live_turn(self):
        yield True

    async def live_act(self, lines: list[str]) -> list[str]:
        self.acts.append(list(lines))
        return [f"{line} (ok)" for line in lines]


class FakeResolver:
    def __init__(self, found: Found, candidates: list[dict]) -> None:
        self.found = found
        self.candidates = candidates
        self.find_calls: list[str] = []
        self.ax_query_calls = 0

    async def find(self, target: str, **_kwargs) -> Found | None:
        self.find_calls.append(target)
        await self.ax_query()
        return self.found

    async def ax_query(self) -> list[dict]:
        self.ax_query_calls += 1
        return list(self.candidates)


def candidate(
    element_id: str,
    label: str,
    x: int,
    y: int,
    w: int = 20,
    h: int = 20,
    role: str = "AXButton",
) -> dict:
    return {
        "role": role,
        "label": label,
        "id": element_id,
        "x": x,
        "y": y,
        "w": w,
        "h": h,
    }


def found_for(c: dict) -> Found:
    return Found(
        x=int(c["x"] + c["w"] / 2),
        y=int(c["y"] + c["h"] / 2),
        label=f"{c['role']} '{c['label']}'",
        via="ax",
        ms=1.0,
        role=c["role"],
        element_id=c.get("id") or None,
        element_name=c.get("label") or None,
    )


def agent_with(c: dict) -> tuple[LiveAgent, FakeSession, FakeResolver]:
    session = FakeSession()
    session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
    resolver = FakeResolver(found_for(c), [c])
    agent = LiveAgent(session, None, resolver, None)
    return agent, session, resolver


def test_unchanged_frame_uses_the_reference_immediately() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        queries_after_find = resolver.ax_query_calls
        result = await agent.tool_act(["click @t1"])
        return result, session.acts, queries_after_find, resolver.ax_query_calls

    result, acts, queries_after_find, queries_after_act = asyncio.run(run())
    assert result["ok"]
    assert acts == [["click 90 40"]]
    assert queries_after_find == queries_after_act == 1


def test_moved_target_is_retargeted_instead_of_clicking_stale_coordinates() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        moved = candidate("save", "Save", 140, 50)
        resolver.candidates = [moved]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert result["ok"]
    assert acts == [["click 150 60"]]
    assert "90 40" not in str(acts)


def test_same_pixels_with_changed_mapping_refreshes_the_reference() -> None:
    async def run() -> tuple[dict, list[list[str]], int]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = [candidate("save", "Save", 140, 50)]
        # The capture moved, but its JPEG is byte-for-byte the same.
        session.ring.push(
            Frame(b"", WIDTH, HEIGHT, session.clock.now(), changed=False, meta={"region": [50, 0, 200, 100]})
        )
        result = await agent.tool_act(["click @t1"])
        return result, session.acts, session.ring.changes

    result, acts, pixel_changes = asyncio.run(run())
    assert result["ok"]
    assert pixel_changes == 1
    assert acts == [["click 150 60"]]


def test_screen_change_during_ax_revalidation_fails_closed() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = [candidate("save", "Save", 140, 50)]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        original_query = resolver.ax_query
        calls = 0

        async def query_then_change() -> list[dict]:
            nonlocal calls
            calls += 1
            result = await original_query()
            if calls == 1:
                session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
            return result

        resolver.ax_query = query_then_change
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert not result["ok"]
    assert "screen changed while verifying" in result["error"]
    assert acts == []


def test_changed_frame_grounder_reference_is_relocated_from_saved_query() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        resolver.found.via = "grounder:test"
        await agent.tool_find("Save button")
        resolver.found = Found(150, 60, "Save button", "grounder:test", 1.0)
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert result["ok"]
    assert acts == [["click 150 60"]]


def test_inline_description_ref_keeps_identity_for_the_next_line() -> None:
    async def run() -> tuple[str | None, dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        line, error = await agent._resolve_line('click @"Save button"')
        resolver.candidates = [candidate("save", "Save", 140, 50)]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        next_line, next_error = await agent._resolve_line("click @t1")
        return line if error is None else None, {"line": next_line, "error": next_error}, session.acts

    line, next_result, _acts = asyncio.run(run())
    assert line == "click 90 40"
    assert next_result == {"line": "click 150 60", "error": None}


def test_stable_identity_can_keep_its_reference_when_its_name_changes() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("play-toggle", "Play", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Play button")
        resolver.candidates = [candidate("play-toggle", "Pause", 80, 30)]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert result["ok"]
    assert acts == [["click 90 40"]]


def test_changed_frame_with_missing_target_fails_closed_without_acting() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = []
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert not result["ok"]
    assert "stale ref t1" in result["error"]
    assert acts == []


def test_duplicate_labels_fail_closed_after_the_screen_changes() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = [
            candidate("", "Save", 80, 30),
            candidate("", "Save", 140, 50),
        ]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert not result["ok"]
    assert "ambiguous" in result["error"]
    assert acts == []


def test_unknown_reference_fails_closed_without_acting() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, _resolver = agent_with(c)
        result = await agent.tool_act(["click @t9"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert not result["ok"]
    assert "unknown ref t9" in result["error"]
    assert acts == []


def test_stale_coordinate_outside_the_new_frame_is_rejected_without_acting() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = [candidate("save", "Save", 190, 90)]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert not result["ok"]
    assert "outside" in result["error"]
    assert acts == []


def test_the_last_valid_coordinate_at_the_frame_boundary_is_accepted() -> None:
    async def run() -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 180, 80, w=19, h=19)
        agent, session, _resolver = agent_with(c)
        await agent.tool_find("Save button")
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run())
    assert result["ok"]
    assert acts == [["click 189 89"]]
