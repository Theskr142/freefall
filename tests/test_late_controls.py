"""Reading a slow app's controls can take longer than the planner's turn waits
for. What a mouse line lands on is then checked against the list that arrives
later, not against the screen before. The planner itself gets the list of the
picture it looks at."""

import asyncio
import json
import re
import time

import pytest
from websockets.exceptions import ConnectionClosed

from brain_host import as_brain_host
from freefall.brain import loop
from freefall.elements import ElementStore, ElementTable
from freefall.providers.fake import FakeProvider
from freefall.types import Frame
from test_brain import DISPLAY, make
from test_server import ack, client, frame, send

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


def rows(role, *names):
    return [dict(n=n, role=role, title=name, x=4, y=4 + 16 * n, w=80, h=14) for n, name in enumerate(names, 1)]


class App:
    """The app's screen as a colour and its controls. `does(line)` is what a step changes."""

    def __init__(self, does, colour, controls):
        self.does, self.colour, self.controls = does, colour, controls


async def windows_client(ws, app, read_s, ended, lists=True):
    """What the Windows client does (clients/core, session.rs capture_once and runner.rs wait_for_task): a quarter of
    a second after a step, and else every second, it sends a picture, then reads the app's controls for `read_s`, then
    sends their list for that picture, or "unchanged". It does one thing at a time."""
    seq, tables, last, due = 17, 0, None, 0.0
    while True:
        event = None
        try:
            async with asyncio.timeout(0.1):
                event = json.loads(await ws.recv())
        except TimeoutError:
            pass
        except ConnectionClosed:
            return
        if event and event["type"] == "computer.commands":
            for c in event["data"]["cmds"]:
                app.does(app, c)
                await ack(ws, c)
            due = time.monotonic() + 0.25
        if event and event["type"] == "task.updated" and event["data"]["state"] in ("done", "stopped"):
            ended.set_result(event["data"])
            return
        if time.monotonic() < due:
            continue
        seq += 1
        shown, controls = app.colour, [dict(e) for e in app.controls]
        await ws.send(frame(seq, shown))
        await send(ws, "media.frame.meta", seq=seq, display=7)
        if lists:
            await asyncio.sleep(read_s)
            same = controls == last
            tables += not same
            more = dict(unchanged=True) if same else dict(elements=controls)
            await send(ws, "ax.elements", table=f"t{tables}", frame_seq=seq, frame=[128, 96], **more)
            last = controls
        due = time.monotonic() + 1.0


def a_task(monkeypatch, app, think, read_s, lists=True):
    """Runs one typed task and returns (how it ended, when each turn of the model began, counted from the step before)."""
    as_brain_host(monkeypatch, "windows")
    began = []

    class Model(FakeProvider):
        async def stream(self, messages, **_):
            began.append(time.monotonic())
            for line in think(len(began), str(messages[-1].content)):
                yield line + "\n"

    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: Model())

    async def go():
        async with client("background", platform="windows", target_app="Files", max_turns=8) as (ws, s):
            s.cfg.decider = "local"  # what the brain uses without an OpenAI key
            ended = asyncio.get_running_loop().create_future()
            app_loop = asyncio.create_task(windows_client(ws, app, read_s, ended, lists))
            try:
                async with asyncio.timeout(20):
                    while lists and s.elements.latest is None:
                        await asyncio.sleep(0.02)
                    await send(ws, "input.text.append", text="do it")
                    return await ended
            finally:
                app_loop.cancel()
                await asyncio.gather(app_loop, return_exceptions=True)

    return asyncio.run(go()), began


def numbers(prompt):
    """name -> number, from the list in the model's prompt."""
    return {name: int(n) for n, name in re.findall(r'^#(\d+) \w+ "([^"]*)"', prompt, re.M)}


# Measured on Windows: small windows 25 to 45 ms, File Explorer 417 and 517 ms, 3,500 rows 731 to 825 ms.
@pytest.mark.parametrize("read_s", [0.04, 0.8], ids=["small window", "3,500 rows"])
def test_the_list_of_the_folder_that_just_opened(monkeypatch, read_s):
    """Open the folder Invoices, then the file May."""

    def does(app, c):
        if c["line"] == "press #1" and app.colour == "white":
            app.colour, app.controls = "gray", rows("row", "April.pdf", "May.pdf", "June.pdf")
        elif c["line"] == "press #2" and app.colour == "gray":
            app.colour, app.controls = "blue", rows("text", "May.pdf is open")

    lists = []

    def think(turn, prompt):
        lists.append(numbers(prompt))
        if turn == 1:
            return [f"press #{lists[0]['Invoices']}"]
        if turn == 2 and "May.pdf" in lists[1]:
            return [f"press #{lists[1]['May.pdf']}"]
        return ['done "ok"']

    app = App(does, "white", rows("row", "Invoices", "Letters", "Photos"))
    a_task(monkeypatch, app, think, read_s)
    assert list(lists[1]) == ["April.pdf", "May.pdf", "June.pdf"]
    assert app.colour == "blue"


def test_still_a_client_that_sends_no_lists_is_not_waited_for(monkeypatch):
    stepped = []

    def does(app, c):
        stepped.append(time.monotonic())
        app.colour = "gray"

    app = App(does, "white", [])
    _, began = a_task(monkeypatch, app, lambda turn, _: ["click 10 10"] if turn == 1 else ['done "ok"'], 0, lists=False)
    assert began[1] - stepped[0] < 0.7


def test_a_list_that_is_overdue_is_not_waited_for_again(monkeypatch):
    # After a refused step the turn waits 1.5 s for a reaction. A list that did not come in that time adds little more.
    waited, wait = [], ElementStore.wait_for

    async def timed(self, seq, w, h, timeout=0.0):
        start = time.monotonic()
        try:
            return await wait(self, seq, w, h, timeout)
        finally:
            waited.append(time.monotonic() - start)

    monkeypatch.setattr(ElementStore, "wait_for", timed)
    brain, *_ = make('done "ok"\n', max_turns=1)
    brain.elements = ElementStore()
    brain.elements.put(controls(1, "Next page"))

    async def go():
        brain.ring.push(Frame(b"current", W, H, brain.clock.now() - 1.4, display=DISPLAY), seq=19)
        await brain.run("go on to the end")

    asyncio.run(go())
    assert 0.2 < waited[0] < 0.6


def test_stop_does_not_wait_for_the_list(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    turns = []

    class Model(FakeProvider):
        async def stream(self, messages, **_):
            turns.append(messages)
            yield 'done "ok"\n'

    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: Model())

    async def go():
        async with client("background", platform="windows", target_app="Files", max_turns=8) as (ws, s):
            s.cfg.decider = "local"
            await send(ws, "ax.elements", table="t1", frame_seq=1, frame=[128, 96], elements=rows("row", "Invoices"))
            await ws.send(frame(18, "white"))
            await send(ws, "media.frame.meta", seq=18, display=7)  # its list never comes
            waits = asyncio.Event()
            wait_for = s.elements.wait_for

            async def seen(*args, **kwargs):
                waits.set()
                return await wait_for(*args, **kwargs)

            monkeypatch.setattr(s.elements, "wait_for", seen)
            await send(ws, "input.text.append", text="do it")
            async with asyncio.timeout(5):
                await waits.wait()
                await asyncio.sleep(0.1)
                began = time.monotonic()
                await s.stop()
            return time.monotonic() - began, s.job.done()

    took, ended = asyncio.run(go())
    assert ended and took < 0.5
    assert not turns


async def mac_client(ws, read_s):
    """What the Mac client does while the screen keeps changing (ClientSession.swift refreshElements): four pictures a
    second, and beside them it reads the controls for `read_s`, one picture at a time, the newest waiting one next."""
    waiting, sending = asyncio.Queue(), asyncio.Lock()

    async def pictures():
        for seq in range(18, 1000):
            async with sending:
                await ws.send(frame(seq, ["white", "gray", "black", "red"][seq % 4]))
                await send(ws, "media.frame.meta", seq=seq, display=7)
            waiting.put_nowait(seq)
            await asyncio.sleep(0.25)

    async def lists():
        more = dict(elements=rows("button", "Play"))
        while True:
            seq = await waiting.get()
            while not waiting.empty():
                seq = waiting.get_nowait()
            await asyncio.sleep(read_s)
            async with sending:
                await send(ws, "ax.elements", table="t1", frame_seq=seq, frame=[128, 96], **more)
            more = dict(unchanged=True)

    async def acks():
        while True:
            event = json.loads(await ws.recv())
            for c in event["data"]["cmds"] if event["type"] == "computer.commands" else ():
                async with sending:
                    await ack(ws, c)

    await asyncio.gather(pictures(), lists(), acks())


def test_a_direct_click_is_not_held_until_its_picture_is_stale(monkeypatch):
    # Live, MCP and Insert send their lines without a turn of the model. A turn may wait longer for the list; a direct
    # click that does goes out for a picture that is too old by then, and is refused.
    as_brain_host(monkeypatch, "macos")
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: FakeProvider())

    async def go():
        async with client("background", platform="macos", target_app="Files") as (ws, s):
            s.cfg.decider = "local"
            job = asyncio.create_task(mac_client(ws, 0.8))
            took, answers = [], []
            try:
                async with asyncio.timeout(40):
                    while s.elements.latest is None:
                        await asyncio.sleep(0.02)
                    for _ in range(8):
                        await asyncio.sleep(0.17)
                        start = time.monotonic()
                        answers.append(str(await s.brain().raw(["click 100 80"])))
                        took.append(time.monotonic() - start)
            finally:
                job.cancel()
                await asyncio.gather(job, return_exceptions=True)
            return took, answers

    took, answers = asyncio.run(go())
    assert not [a for a in answers if "stale_target" in a]
    assert sum(took) / len(took) < 1.3
