"""A step in File Explorer or on a long page: does the model get the list of controls for the picture it is looking at?

What the Windows client does (clients/core, session.rs capture_once and runner.rs wait_for_task): a quarter of a second
after a step, and else every second, it sends a picture, then reads the app's controls, then sends their list for that
picture, or the word "unchanged". It does one thing at a time. The reading times were taken on Windows: Notepad and
small windows 25 to 45 ms, File Explorer 417 and 517 ms, a page with 4,000 parts 456 to 473 ms, a list of 3,500 rows
731 to 825 ms.

Offline: the real brain session, synthetic pictures and controls, a made-up model. No window, no input, no network.
"""

import asyncio
import json
import re
import time

import pytest
from websockets.exceptions import ConnectionClosed

from brain_host import as_brain_host
from freefall.providers.fake import FakeProvider
from test_server import ack, client, frame, send

SMALL, EXPLORER, LONG_PAGE, LONG_LIST = 0.04, 0.42, 0.47, 0.8
READ = pytest.mark.parametrize(
    "read_s", [SMALL, EXPLORER, LONG_PAGE, LONG_LIST], ids=["small window", "File Explorer", "long page", "3,500 rows"]
)


def rows(role, *names, values=()):
    out = [dict(n=n, role=role, title=name, x=4, y=4 + 16 * n, w=80, h=14) for n, name in enumerate(names, 1)]
    for row, value in zip(out, values):
        if value:
            row["value"] = value
    return out


class App:
    """The app's screen as a colour and its controls. `does(line)` is what a step changes."""

    def __init__(self, does, colour, controls):
        self.does, self.colour, self.controls = does, colour, controls
        self.ran = []


async def windows_client(ws, app, read_s, ended, lists=True):
    """One loop, like the real one: take what comes for at most 100 ms, else a picture and its list when one is due."""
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
                app.ran.append(c["line"])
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


@READ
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
    print("lists:", lists, "ran:", app.ran)
    assert list(lists[1]) == ["April.pdf", "May.pdf", "June.pdf"]
    assert app.colour == "blue"


@READ
def test_every_field_of_a_long_form_can_be_named(monkeypatch, read_s):
    """Fill in the form: Anna, Berg, Bonn. The page stays, only the text in it changes."""
    want = ["Anna", "Berg", "Bonn"]
    names = ["First name", "Last name", "City"]
    have = [""] * 3
    shades = ["white", "silver", "gray", "black"]

    def does(app, c):
        if m := re.fullmatch(r'type #(\d) "(.*)"', c["line"]):
            have[int(m[1]) - 1] = m[2]
            app.controls = rows("field", *names, values=have)
            app.colour = shades[sum(map(bool, have))]

    without = []

    def think(turn, prompt):
        lists = numbers(prompt)
        if turn > 3:
            return ['done "ok"']
        if names[turn - 1] not in lists:
            without.append(turn)
            return ['done "no list"']
        return [f'type #{lists[names[turn - 1]]} "{want[turn - 1]}"']

    a_task(monkeypatch, App(does, "white", rows("field", *names)), think, read_s)
    print("filled in:", have, "| turns without a list:", without)
    assert have == want


def test_still_a_client_that_sends_no_lists_is_not_waited_for(monkeypatch):
    stepped = []

    def does(app, c):
        stepped.append(time.monotonic())
        app.colour = "gray"

    app = App(does, "white", [])
    _, began = a_task(monkeypatch, app, lambda turn, _: ["click 10 10"] if turn == 1 else ['done "ok"'], 0, lists=False)
    print(f"next turn after {began[1] - stepped[0]:.2f} s")
    assert began[1] - stepped[0] < 0.7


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


def test_a_direct_click_does_not_wait_long_for_a_list(monkeypatch):
    """A spoken click or one from MCP: the picture moved on and its list does not come."""
    as_brain_host(monkeypatch, "windows")

    async def go():
        async with client("background", platform="windows", target_app="Files") as (ws, s):
            await send(ws, "ax.elements", table="t1", frame_seq=1, frame=[128, 96], elements=rows("row", "Invoices"))
            await ws.send(frame(18, "white"))
            await send(ws, "media.frame.meta", seq=18, display=7)
            async with asyncio.timeout(8):
                while s.ring.newest() is None or s.ring.newest().seq != 18:
                    await asyncio.sleep(0.01)
                began = time.monotonic()
                act = asyncio.create_task(s.call("act", lines=["click 40 28"]))
                while (event := json.loads(await ws.recv()))["type"] != "computer.commands":
                    pass
                took = time.monotonic() - began
                await ack(ws, event["data"]["cmds"][0])
                await act
            return took

    took = asyncio.run(go())
    print(f"sent after {took:.2f} s")
    assert took < 1.4
