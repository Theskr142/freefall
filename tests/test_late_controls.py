"""Reading a slow app's controls can take longer than the planner's turn waits
for. What a mouse line lands on is then checked against the list that arrives
later, not against the screen before."""

import asyncio
import time

import pytest

from freefall.brain import loop
from freefall.elements import ElementStore, ElementTable
from freefall.types import Frame
from test_brain import DISPLAY, make

W, H = 1280, 831


def controls(seq, title, role="button", **extra):
    return ElementTable(f"t{seq}", seq, W, H, {1: dict(role=role, title=title, x=10, y=10, w=80, h=40, **extra)})


def run(script, before, after=None, late=0.0, planner=0.0):
    """One task on frame 19. The list for the frame before is there from the
    start. `after` arrives `late` seconds after the planner was asked, which
    writes its first line after `planner` seconds."""
    brain, provider, backend, decider = make(script, max_turns=2)
    brain.ring.push(Frame(b"current", W, H, 1, display=DISPLAY), seq=19)
    store = brain.elements = ElementStore()
    store.put(before)
    asked, stream = [], provider.stream

    async def confirm(cmd, verdict):
        asked.append(verdict.reason)
        return False

    async def slow(messages, **kwargs):
        if after is not None and store.latest is before:
            asyncio.get_running_loop().call_later(late, store.put, after)
        await asyncio.sleep(planner)
        async for chunk in stream(messages, **kwargs):
            yield chunk

    brain.gate.live, brain.gate.confirm, provider.stream = True, confirm, slow
    result = asyncio.run(brain.run("go on to the end"))
    clicks = [e.kind for e in backend.posted].count("mouse_down")
    return result, clicks, asked, provider, decider


@pytest.mark.parametrize("line", ["click 40 30", "double 40 30", "drag 600 600 40 30"])
@pytest.mark.parametrize(("late", "planner"), [(0.05, 0.3), (0.4, 0.0)])
def test_a_list_that_comes_late_still_names_the_click(line, late, planner):
    # While the planner thinks, or after its line is written and checked.
    _, clicks, asked, provider, _ = run(
        f'{line}\ndone "ok"\n', controls(18, "Next page"), controls(19, "Delete all files"), late, planner
    )
    assert asked == ['target is button "Delete all files"']
    assert clicks == 0
    # The planner is not shown names from the screen before.
    assert "Next page" not in provider.calls[0]["messages"][1].content


def test_letting_go_of_the_mouse_is_checked_too():
    script = 'move 40 30\nhold mouse\nrelease mouse\ndone "ok"\n'
    _, _, asked, _, _ = run(script, controls(18, "Next page"), controls(19, "Delete all files"), 0.4)
    assert asked and set(asked) == {'target is button "Delete all files"'}


@pytest.mark.parametrize(("late", "planner"), [(0.05, 0.3), (0.4, 0.0)])
def test_a_harmless_late_name_does_not_ask(late, planner):
    result, clicks, asked, _, decider = run(
        'click 40 30\ndone "ok"\n', controls(18, "Delete all files"), controls(19, "Next page"), late, planner
    )
    assert result.status == "done" and clicks == 1 and not asked
    assert sum("risk" in c["questions"] for c in decider.calls) == 1  # one check a line, as before


@pytest.mark.parametrize(("before", "asks"), [("Next page", False), ("Delete all files", True)])
def test_a_list_that_never_comes_costs_one_short_wait(monkeypatch, before, asks):
    # The list from the screen before is better than no name. It does not make
    # every click in a slow app ask, and the second click does not wait again.
    monkeypatch.setattr(loop, "NAMES_WAIT_S", 0.5)
    waits, wait = [], ElementStore.wait_for

    async def timed(self, seq, w, h, timeout=0.3):
        start = time.monotonic()
        try:
            return await wait(self, seq, w, h, timeout)
        finally:
            waits.append(time.monotonic() - start)

    monkeypatch.setattr(ElementStore, "wait_for", timed)
    _, clicks, asked, _, _ = run('click 40 30\nclick 50 30\ndone "ok"\n', controls(18, before))
    assert bool(asked) == asks and clicks == (0 if asks else 2)
    if not asks:
        assert len(waits) == 3 and waits[1] < 1.0 and waits[2] < 0.1


def test_a_client_without_lists_never_waits(monkeypatch):
    monkeypatch.setattr(loop, "NAMES_WAIT_S", 60.0)
    brain, _, backend, _ = make('click 40 30\ndone "ok"\n')
    brain.elements = ElementStore()
    assert asyncio.run(brain.run("go on to the end")).status == "done"
    assert [e.kind for e in backend.posted].count("mouse_down") == 1


def test_typing_into_a_field_named_by_a_late_list_does_not_ask():
    result, clicks, asked, _, _ = run(
        'click 40 30\ntype "two words"\ndone "ok"\n',
        controls(18, "Next page"),
        controls(19, "Notes", role="field"),
        0.05,
        0.3,
    )
    assert result.status == "done" and clicks == 1 and not asked


def test_a_change_during_the_turn_is_checked_by_its_new_name():
    # The planner saw the matching list; the app then put another control there.
    _, clicks, asked, provider, _ = run(
        'click 40 30\ndone "ok"\n', controls(19, "Next page"), controls(20, "Delete all files"), 0.05, 0.3
    )
    assert asked == ['target is button "Delete all files"'] and clicks == 0
    assert "Next page" in provider.calls[0]["messages"][1].content
