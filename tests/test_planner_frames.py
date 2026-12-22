"""The planner and its screen-change watcher must start from the same frame."""

import asyncio
from types import SimpleNamespace

import pytest

from freefall.brain import loop
from freefall.elements import ElementStore, ElementTable
from freefall.types import Frame
from test_brain import DISPLAY, make


@pytest.mark.parametrize("state", ["ready", "held", "cleared", "recovered"])
def test_capture_hold_during_table_wait_needs_a_fresh_pair(state):
    from freefall.config import Config
    from freefall.server.session import Session
    from test_server import frame

    session = Session(Config(provider="fake", decider="fake"), ws=None)
    session.media(frame(17))
    brain, provider, backend, _ = make('done "seen"\n', frames_per_turn=3, max_turns=1)
    brain.ring = session.ring
    brain.frames_held = lambda: session.frames_held
    brain.frame_ready = lambda f: session.frame_hold(f) is None
    store = brain.elements = session.elements
    store.put(ElementTable("old", 16, 128, 96, {}))
    wait, stream = store.wait_for, provider.stream
    seen = []

    def recover():
        session.note_frames_held(None)
        session.media(frame(19, "blue"))
        store.put(ElementTable("fresh", 19, 128, 96, {}))

    def update():
        if state != "ready":
            session.note_frames_held("capture paused")
        session.media(frame(18, "red"))
        store.put(ElementTable("during", 18, 128, 96, {}))
        if state == "cleared":
            session.note_frames_held(None)
        if state == "recovered":
            recover()

    async def wait_for(seq, w, h, timeout):
        if seq == 17:
            asyncio.get_running_loop().call_soon(update)
        table = await wait(seq, w, h, timeout)
        if state in {"held", "cleared"} and seq == 17:
            assert session.frame_hold(session.ring.newest()) is not None
            asyncio.get_running_loop().call_soon(recover)
        return table

    def record(messages, **kwargs):
        seen.append([f.seq for f in kwargs["images"]])
        return stream(messages, **kwargs)

    store.wait_for, provider.stream = wait_for, record
    result = asyncio.run(brain.run("Describe the screen"))
    assert result.status == "done" and not backend.posted
    assert seen == ([[17, 18]] if state == "ready" else [[19]])
    assert brain.table.frame_seq == seen[0][-1]


@pytest.mark.parametrize("clear", [False, True])
def test_watcher_ignores_in_flight_capture_until_recovery(monkeypatch, clear):
    brain, _, _, decider = make("")
    brain.task = "Describe the screen"
    base = brain.ring.newest()
    brain.frames_held = lambda: held
    brain.frame_ready = lambda f: f.seq >= 3
    held = None
    steps = iter([2, 3, None])

    async def tick(_):
        nonlocal held
        seq = next(steps)
        if seq is None:
            raise asyncio.CancelledError
        if seq == 3:
            assert not decider.calls
        held = ("capture paused", 0) if seq == 2 and not clear else None
        brain.ring.push(Frame(bytes([seq]), 1280, 831, seq))

    monkeypatch.setattr(loop, "asyncio", SimpleNamespace(sleep=tick, timeout=asyncio.timeout))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(brain._replan_watch(base))
    assert [c["questions"] for c in decider.calls] == [["needs_replan"]]


@pytest.mark.parametrize("between_polls", [True, False])
@pytest.mark.parametrize("color", ["red", "blue", "white"])
def test_watch_compares_recovered_pixels_to_the_planners_view(monkeypatch, between_polls, color):
    from freefall.config import Config
    from freefall.server.session import Session
    from test_server import frame

    session = Session(Config(provider="fake", decider="fake"), ws=None)
    session.media(frame(17, "white"))
    brain, _, _, decider = make("")
    brain.task = "Describe the screen"
    brain.ring = session.ring
    brain.frames_held = lambda: session.frames_held
    brain.frame_ready = lambda f: session.frame_hold(f) is None
    base = brain.ring.newest()
    checked = []
    decide = decider.decide

    async def record(questions, **kwargs):
        checked.extend(f.seq for f in kwargs["images"])
        return await decide(questions, **kwargs)

    polls = iter([18, 19, 20] if not between_polls else [18, 20])

    async def tick(_):
        seq = next(polls, None)
        if seq is None:
            raise asyncio.CancelledError
        if seq == 18:
            session.note_frames_held("capture paused")
            session.media(frame(18, "red"))
            if not between_polls:
                return
        if seq != 20:
            session.note_frames_held(None)
            session.media(frame(19, color))
            assert brain.ring.newest().changed == (color != "red")
        else:
            session.media(frame(20, color))

    decider.decide = record
    monkeypatch.setattr(loop, "asyncio", SimpleNamespace(sleep=tick, timeout=asyncio.timeout))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(brain._replan_watch(base))
    assert checked == ([] if color == "white" else [19])


@pytest.mark.parametrize("table_seq", [3, 19, 20])
def test_only_the_shown_frames_controls_reach_the_prompt_and_hit_test(table_seq):
    brain, provider, backend, _ = make('done "seen"\n')
    brain.ring.push(Frame(b"current", 1280, 831, 1, display=DISPLAY), seq=19)
    store = brain.elements = ElementStore()
    button = dict(role="AXButton", title="Continue", x=10, y=10, w=40, h=20)
    store.put(ElementTable("controls", table_seq, 1280, 831, {1: button}))

    result = asyncio.run(brain.run("Describe the screen"))

    assert result.status == "done" and not backend.posted
    assert len(provider.calls) == 1
    prompt = provider.calls[0]["messages"][1].content
    assert ('button "Continue"' in prompt) == (table_seq == 19)
    assert brain._hit(30, 20) == (button if table_seq == 19 else None)


def test_known_animation_after_a_dialog_does_not_hide_it(monkeypatch):
    from test_replan_ax import BANNER, DIALOG, _brain, _frame

    brain, decider = _brain()
    base = brain.ring.push(_frame(1, 0.0))
    brain._changing_areas = [BANNER]
    polls = iter([True, False])

    async def tick(_):
        if not next(polls):
            raise asyncio.CancelledError
        brain.ring.push(_frame(2, rect=DIALOG))
        brain.ring.push(_frame(3, rect=BANNER))
        brain.elements.receive({"table": "e1", "frame_seq": 3, "frame": [1280, 831], "unchanged": True})

    monkeypatch.setattr(loop, "asyncio", SimpleNamespace(sleep=tick, timeout=asyncio.timeout))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(brain._replan_watch(base))
    assert [c["questions"] for c in decider.calls] == [["needs_replan"]]
    assert brain.replans_skipped == 0


@pytest.mark.parametrize(
    ("width", "table_seq", "ahead"),
    # ahead: the Mac app sent more pictures while it read the list for this one
    [(1280, 2, 0), (1500, 2, 0), (1280, 1, 0), (1280, 2, 1), (1500, 2, 3)],
)
def test_a_newer_screenshot_is_used_when_its_table_is_ready(width, table_seq, ahead):
    brain, provider, _, _ = make('done "seen"\n', frames_per_turn=2)
    store = brain.elements = ElementStore()
    store.put(ElementTable("old", 0, 1280, 831, {}))
    button = dict(role="AXButton", title="Continue", x=width - 50, y=10, w=40, h=20)
    fresh = ElementTable("new", table_seq, width, 831, {1: button})
    wait, stream = store.wait_for, provider.stream
    waits, seen = [], []

    def update():
        brain.ring.push(Frame(b"new", width, 831, 0, display=DISPLAY))
        for n in range(ahead):
            brain.ring.push(Frame(b"next%d" % n, width, 831, 0, display=DISPLAY))
        store.put(fresh)

    async def wait_for(seq, w, h, timeout):
        waits.append(seq)
        asyncio.get_running_loop().call_soon(update)
        return await wait(seq, w, h, timeout)

    def record(messages, **kwargs):
        seen.extend(f.seq for f in kwargs["images"])
        return stream(messages, **kwargs)

    store.wait_for = wait_for
    provider.stream = record
    result = asyncio.run(brain.run("Describe the button"))
    assert result.status == "done"
    assert waits == [1]
    assert seen == list(range(1, table_seq + 1))
    assert brain.table is fresh
    assert f'button "Continue" @{width - 30},20' in provider.calls[0]["messages"][1].content


@pytest.mark.parametrize("change", ["duplicate", "caret", "dialog", "clock tie"])
def test_replan_uses_the_latest_image_before_a_stale_click(change):
    brain, provider, backend, decider = make(["click 20 50\n", 'done "updated"\n'], replan_check=True)
    brain.clock.now = lambda: 0.0
    decider.answers["needs_replan"] = 0.95
    stream, decide = provider.stream, decider.decide
    shown, checked = [], []

    async def record(questions, **kwargs):
        if questions[0].name == "needs_replan":
            checked.append(kwargs["images"][0].seq)
        return await decide(questions, **kwargs)

    async def reply(messages, **kwargs):
        shown.append(kwargs["images"][-1].seq)
        if len(shown) == 1:
            # The provider starts before the watcher has even run. A clock
            # reading can tie, and a caret or duplicate can hide a large change.
            if change == "clock tie":
                brain.ring.push(Frame(b"moved", 1280, 831, 0))
            elif change == "dialog":
                brain.ring.push(Frame(b"dialog", 1280, 831, 1, meta={"windows": 2, "changed_rect": [0, 0, 1, 1]}))
            else:
                brain.ring.push(Frame(b"moved", 1280, 831, 1))
                caret = change == "caret"
                brain.ring.push(
                    Frame(
                        b"caret" if caret else b"moved",
                        1280,
                        831,
                        2,
                        changed=caret,
                        meta={"changed_rect": [0, 0, 1, 1]},
                    )
                )
            await asyncio.wait_for(brain.interrupted.wait(), timeout=2)
        async for chunk in stream(messages, **kwargs):
            yield chunk

    provider.stream, decider.decide = reply, record
    result = asyncio.run(brain.run("Select the blue square"))
    latest = brain.ring.newest().seq
    assert checked == [latest]
    assert shown == [1, latest]
    assert result.status == "done" and not backend.posted


@pytest.mark.parametrize("restored", [False, True])
def test_replan_skips_expected_restored_and_already_checked_changes(monkeypatch, restored):
    brain, _, _, decider = make("")
    brain.task = "Select the blue square"
    base = brain.ring.newest()
    brain._last_dispatch_t = 1
    if restored:
        brain.ring.push(Frame(b"brief", 1280, 831, 2))
        brain.ring.push(Frame(base.jpeg, 1280, 831, 2.5))
        brain.ring.push(Frame(base.jpeg, 1280, 831, 3, changed=False))
    else:
        # The response is inside the grace period, even though the
        # duplicate after it is outside.
        brain.ring.push(Frame(b"response", 1280, 831, 1.5))
        brain.ring.push(Frame(b"response", 1280, 831, 2.5, changed=False))
        brain.ring.push(Frame(b"caret", 1280, 831, 3, meta={"changed_rect": [0, 0, 1, 1]}))
    polls = iter([None, b"new", b"new", None])

    async def tick(_):
        image = next(polls, False)
        if image is False:
            raise asyncio.CancelledError
        if image:
            brain.ring.push(Frame(image, 1280, 831, 4, changed=image != brain.ring.newest().jpeg))

    monkeypatch.setattr(loop, "asyncio", SimpleNamespace(sleep=tick, timeout=asyncio.timeout))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(brain._replan_watch(base))
    assert [c["questions"] for c in decider.calls] == [["needs_replan"]]
    assert not brain.interrupted.is_set()
