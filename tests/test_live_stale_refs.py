"""Regression tests for stale Live find references."""

from __future__ import annotations

import asyncio
from contextlib import contextmanager

from freefall.live.agent import LiveAgent
from freefall.live.resolve import Found, Resolver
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

    async def live_act(self, lines: list[str], named=()) -> list[str]:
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


def test_a_window_that_moves_during_the_second_look_fails_closed() -> None:
    async def run(**frame) -> tuple[dict, list[list[str]]]:
        c = candidate("save", "Save", 80, 30)
        agent, session, resolver = agent_with(c)
        await agent.tool_find("Save button")
        resolver.candidates = [candidate("save", "Save", 140, 50)]
        session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now()))
        original_query = resolver.ax_query

        async def query_then_change() -> list[dict]:
            result = await original_query()
            session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now(), **frame))
            return result

        resolver.ax_query = query_then_change
        result = await agent.tool_act(["click @t1"])
        return result, session.acts

    result, acts = asyncio.run(run(meta={"region": [50, 0, 200, 100]}))
    assert not result["ok"]
    assert "window moved while verifying" in result["error"]
    assert acts == []
    # Only the picture changed (a clock, a video): the place just read counts.
    result, acts = asyncio.run(run())
    assert result["ok"] and acts == [["click 150 60"]]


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


# "Where is the blue shirt?", then "click it", with the real resolver and a
# client that sends a picture every second, also when nothing moved.


def control(name: str, y: int, element_id: str = "", role: str = "button") -> dict:
    return {"role": role, "title": name, "id": element_id, "x": 20, "y": y, "w": 80, "h": 20}


class PictureFinder:
    """A picture model that answers after the next picture has arrived."""

    name = "test"

    def __init__(self, session: FakeSession, moving: bool) -> None:
        self.session, self.calls = session, 0
        self.moving = moving  # a clock or a video changes every picture

    async def locate(self, _target, _frame):
        self.calls += 1
        show(self.session, changed=self.moving)
        return 60, 40


def show(session: FakeSession, **kw) -> None:
    session.ring.push(Frame(b"", WIDTH, HEIGHT, session.clock.now(), **{"changed": False, **kw}))


async def find_then_click(target: str, before: list[dict], after: list[dict] | None = None, moving=False, **frame):
    """The clicks and the answer. `after`: the controls once something changed."""
    session, rows = FakeSession(), [before]
    show(session, changed=True)

    async def ax_query() -> list[dict]:
        return list(rows[-1])

    finder = PictureFinder(session, moving)
    agent = LiveAgent(session, None, Resolver(ax_query, finder, session.ring.newest), None)
    assert (await agent.tool_find(target))["found"]
    if after is not None:
        rows.append(after)
        show(session, **(frame or {"changed": True}))
    show(session, **{k: v for k, v in frame.items() if k == "meta"})
    result = await agent.tool_act(["click @t1"])
    return [line for lines in session.acts for line in lines], result, finder.calls


def test_a_spot_found_in_the_picture_can_be_clicked_while_nothing_moves() -> None:
    clicks, _result, calls = asyncio.run(find_then_click("blue shirt", [control("Close", 10)]))
    assert clicks == ["click 60 40"] and calls == 1


def test_a_spot_found_in_the_picture_can_be_clicked_next_to_a_video() -> None:
    clicks, _result, calls = asyncio.run(find_then_click("blue shirt", [control("Close", 10)], moving=True))
    assert clicks == ["click 60 40"] and calls == 2  # looked for once more


ROWS = [control(f"More options for {who}", y, "MoreButton") for who, y in (("Anna", 10), ("Ben", 40), ("Cleo", 70))]


def test_a_button_whose_id_every_row_has_goes_by_its_name() -> None:
    assert asyncio.run(find_then_click("More options for Ben", ROWS))[0] == ["click 60 50"]
    moved = [control("More options for Zoe", 10, "MoreButton")] + [dict(r, y=r["y"] + 20) for r in ROWS]
    assert asyncio.run(find_then_click("More options for Ben", ROWS, moved))[0] == ["click 60 70"]
    # Only Ben was there at first, then the list was filled.
    assert asyncio.run(find_then_click("More options for Ben", ROWS[1:2], moved))[0] == ["click 60 70"]


def test_the_same_button_of_another_row_is_never_pressed() -> None:
    clicks, result, _calls = asyncio.run(find_then_click("More options for Ben", ROWS, ROWS[2:]))
    assert clicks == [] and "no longer on screen" in result["error"]


def test_a_file_whose_id_is_its_place_in_the_list_goes_by_its_name() -> None:
    before = [control("report 02", 10, "0", "row"), control("report 03", 40, "1", "row")]
    after = [control(f"report 0{n + 1}", 10 + 30 * n, str(n), "row") for n in range(3)]
    assert asyncio.run(find_then_click("report 03", before, after))[0] == ["click 60 80"]
    clicks, result, _calls = asyncio.run(find_then_click("report 03", before, after[:2]))
    assert clicks == [] and "no longer on screen" in result["error"]


def test_a_control_that_moved_or_whose_window_moved_is_looked_up_again() -> None:
    before, after = [control("Save", 10, "save")], [control("Save", 60, "save")]
    assert asyncio.run(find_then_click("Save", before, after))[0] == ["click 60 70"]
    # The same picture, but the window is somewhere else.
    meta = {"region": [50, 0, 200, 100]}
    assert asyncio.run(find_then_click("Save", before, after, changed=False, meta=meta))[0] == ["click 60 70"]


def test_a_control_that_went_away_is_not_pressed() -> None:
    for after in ([], [control("Delete", 10, "delete")]):
        clicks, result, _calls = asyncio.run(find_then_click("Save", [control("Save", 10, "save")], after))
        assert clicks == [] and "no longer on screen" in result["error"]
