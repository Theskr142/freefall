"""A user, a planner and a client that do things in random order, late or not
at all, against the real server session, with a made-up Live model that comes and
goes. Offline: made-up planner and client, no input anywhere. Looks for:
  A  a command that goes out after a stop, before anything new was asked
  B  a task that never ends, or a label that stays on Working
  C  an exception nobody caught, or bad_event for a valid event
  D  something still running after the client has gone
  E  Live: on for one side and off for the other, or a model never closed
Seeds: SEEDS=0-200. One seed again: SEEDS=17-18."""

import asyncio
import contextlib
import json
import logging
import os
import random
import time
import traceback

from brain_host import as_brain_host
from freefall.decide.fake import FakeDecider
from freefall.live.base import LiveEvent
from freefall.live.fake import FakeLiveBackend
from freefall.providers.base import ProviderError
from freefall.providers.fake import FakeProvider
from freefall.server.session import HEADER, Session
from test_server import client, frame, send

LINES = [
    "click 10 20",
    "click 60 40",
    'type "hello"',
    "press tab",
    "press ctrl+w",  # asks
    "press delete",
    "scroll 30 30 0 3",
    "wait 50",
    "move 20 20",
    "hold ctrl",
    "release ctrl",
    "hold mouse",
    "release mouse",
    "drag 10 10 60 60",
    'note "seen"',
    'say "one moment"',
    'say "Which one?"',
    'open "Notes"',
    "inspect 10 10 40 40",
    "copy 10 10 40 40",
    'task "a second thing"',
    "press #1",
    'type #2 "Ann"',
    "circle 40 40 10",
    "clear",
    "this is no command",
]
ASKS = ["open the notes", "send it", "scroll down", "next tab", "write hello", "again"]


class Planner(FakeProvider):
    def __init__(self, rnd):
        super().__init__()
        self.rnd, self.calm, self.turns = rnd, False, 0

    async def stream(self, *a, **kw):
        r = self.rnd
        self.turns += 1
        if self.calm:
            yield 'done "ok"\n'
            return
        await asyncio.sleep(r.choice([0, 0, 0.01, 0.05, 0.2]))
        if r.random() < 0.06:
            raise ProviderError("HTTP 503 from example: busy", status=503)
        for _ in range(r.randint(0, 4)):
            line = r.choice(LINES) + "\n"
            cut = r.randint(0, len(line))
            yield line[:cut]
            if r.random() < 0.3:
                await asyncio.sleep(r.choice([0, 0.01, 0.05]))
            yield line[cut:]
        if r.random() < 0.05:
            raise ProviderError("the connection dropped")
        if r.random() < 0.35:
            yield 'done "ok"\n'


TOOLS = [
    ("act", dict(lines=['click @"Send"'])),
    ("act", dict(lines=["wait 50", 'click @"Send"', "press enter"])),
    ("act", dict(lines=['click @"Name"', 'type "Ann"'])),
    ("act", dict(lines=['type @"Name" "Ann"'])),
    ("act", dict(lines=['click @"something else"'])),
    ("act", dict(lines=["press ctrl+w"])),
    ("act", dict(lines=["press ctrl+a", 'type @"Name" "Bo"'])),
    ("act", dict(lines=['scroll @"page" 0 300'])),
    ("act", dict(lines=["nonsense"])),
    ("find", dict(target="Send")),
    ("find", dict(target="nothing like it")),
    ("check", dict(question="Is it sent?")),
    ("say", dict(text="hello")),
    ("task", dict(op="delegate", text="open the notes")),
    ("task", dict(op="delegate", text="scroll down")),
    ("task", dict(op="stop")),
    ("task", dict(op="status")),
    ("task", dict(op="add", text="later")),
    ("draw", dict(lines=["circle 40 40 10"])),
    ("gone", dict(x=1)),
]


class Talker(FakeLiveBackend):
    """A Live model that connects late or not at all, calls tools when it likes,
    answers slowly, takes calls back and sometimes hangs up."""

    def __init__(self, rnd, made):
        super().__init__("walk")
        self.rnd, self.calm, self.hush, self.life = rnd, False, False, None
        self.up = self.shut = False
        self.note = NOTES[CURRENT.get()]
        made.append(self)

    async def slow(self, *waits):
        await asyncio.sleep(0 if self.calm else self.rnd.choice(waits))

    async def connect(self, system, tools):
        self.note("   model connects")
        await self.slow(0, 0, 0.05, 0.3, 0.8)
        if not self.calm and self.rnd.random() < 0.15:
            self.note("   model does not connect")
            raise ConnectionError("fixture")
        self.note("   model is up")
        await super().connect(system, tools)
        self.up, self.life = True, asyncio.create_task(self.talks())

    async def talks(self):
        r, n = self.rnd, 0
        while True:
            await asyncio.sleep(r.choice([0.01, 0.05, 0.15, 0.4]))
            if self.calm or self.hush:
                continue
            do = r.random()
            if do < 0.55:
                n += 1
                name, args = r.choice(TOOLS)
                cid = f"c{n if r.random() < 0.95 else max(1, n - 1)}"
                self.q.put_nowait(LiveEvent("tool_call", call_id=cid, name=name, args=dict(args)))
            elif do < 0.62:
                self.q.put_nowait(LiveEvent("tool_cancel", args={"ids": [f"c{n}"]}))
            elif do < 0.70:
                self.q.put_nowait(LiveEvent("activity", active=r.random() < 0.5))
            elif do < 0.76:
                self.q.put_nowait(LiveEvent("transcript_in", text=r.choice(["stop", "go on", "wait"]), final=True))
            elif do < 0.82:
                self.q.put_nowait(LiveEvent("transcript_out", text="yes "))
            elif do < 0.88:
                self.q.put_nowait(LiveEvent("audio_out", audio=b"\0\0" * 240))
            elif do < 0.94:
                self.q.put_nowait(LiveEvent(r.choice(["interrupted", "turn_complete"])))
            elif do < 0.97:
                self.q.put_nowait(LiveEvent("error", text="odd"))
            else:
                self.note("   model hangs up")
                self.q.put_nowait(LiveEvent("closed"))
                return

    async def send_audio(self, pcm, rate):
        await self.slow(0, 0, 0.02, 0.2)

    async def send_text(self, text):
        await self.slow(0, 0.1)

    async def send_tool_result(self, call_id, name, result):
        await self.slow(0, 0, 0.05, 0.5)
        self.results.append((name, result))

    async def close(self):
        self.shut = True
        self.note("   model closes")
        if self.life is not None:
            self.life.cancel()
        await self.slow(0, 0, 0.1, 0.5)
        await super().close()


class Finder:
    """In place of the model that finds a control in the picture."""

    calls = input_tokens = output_tokens = 0
    name = "fake"

    def __init__(self, *_):
        self.rnd = random.Random(CURRENT.get())

    async def locate(self, target, frame):
        await asyncio.sleep(self.rnd.choice([0, 0.05, 0.3]))
        return self.rnd.choice([None, (20, 20), (60, 50)])


async def walk(seed, planners, mode):
    rnd = random.Random(seed)
    planner = planners[seed] = Planner(random.Random(seed + 10_000))
    found, log, tasks, quiet = [], [], {}, {"since": None, "calm": False}
    models = MODELS[seed] = []
    live = {"on": False}
    sent = {"live.stop": 0, "computer.input.nack": 0}
    handled = HANDLED[seed] = dict(sent)
    t0 = time.monotonic()

    def note(*what):
        log.append((round(time.monotonic() - t0, 3), *what))

    CURRENT.set(seed)
    NOTES[seed] = note
    async with client(
        mode,
        platform="windows",
        target_app="Notes",
        app_pid=4242,
        capabilities=["ax.query", "ax.elements", "draw", "routines"],
        drive_consent=mode == "drive",
    ) as (ws, s):
        s.cfg.provider = "openrouter:test/planner"
        s.cfg.app_response_timeout_s = 0.15
        s.cfg.max_turns = 6
        s.cfg.grounder = "fake:finder"
        later = set()

        async def stops(kind, **data):
            """Sent, and how to wait until the server has done it."""
            sent[kind] += 1
            await send(ws, kind, **data)

        async def obeyed():
            async with asyncio.timeout(10):
                while handled != sent:
                    await asyncio.sleep(0.01)

        def soon(delay, coro):
            async def run():
                await asyncio.sleep(delay)
                try:
                    await coro
                except Exception as e:
                    note("client send failed", type(e).__name__)

            t = asyncio.create_task(run())
            later.add(t)
            t.add_done_callback(later.discard)

        async def reader():
            async for raw in ws:
                if isinstance(raw, bytes):
                    continue
                e = json.loads(raw)
                k, d = e["type"], e["data"]
                if k == "computer.commands":
                    c = d["cmds"][0]
                    note("cmd", c["cmd_id"], c["line"])
                    if quiet["since"] is not None and not c["line"].startswith(("release", "move")):
                        found.append(f"A: {c['line']} after a stop")
                    how = 0.0 if quiet["calm"] else rnd.random()
                    res = dict(cmd_id=c["cmd_id"], at=1, ok=True)
                    if how > 0.85:
                        res = dict(cmd_id=c["cmd_id"], at=1, ok=False, error=rnd.choice(["stale_target", "no_target_app", "element_disabled: x", "odd"]))
                    if 0.80 < how <= 0.85 and not quiet["calm"]:
                        note("no ack")
                        continue
                    wait = 0 if quiet["calm"] else rnd.choice([0, 0, 0.01, 0.1, 0.3])
                    soon(wait, send(ws, "computer.command.results", results=[res]))
                    if rnd.random() < 0.1:
                        soon(wait + 0.05, send(ws, "computer.command.results", results=[res]))
                elif k == "confirm.request":
                    note("asks", d["summary"])
                    how = rnd.random()
                    if quiet["calm"] or how < 0.8:
                        yes = rnd.random() < 0.6
                        soon(rnd.choice([0, 0.05, 0.3]), send(ws, "confirm.reply", confirm_id=d["confirm_id"], approved=yes))
                    else:
                        note("no answer")
                elif k == "task.updated":
                    tasks[d["task_id"]] = "noted" if d["title"] == "later" else d["state"]
                    note("task", d["task_id"], d["state"])
                elif k == "ax.query":
                    soon(rnd.choice([0, 0.05, 0.4]), send(ws, "ax.result", query_id=d["query_id"], elements=[], windows=[], frame=[128, 96]))
                elif k == "computer.label.updated":
                    note("label", d["label"])
                elif k == "error":
                    note("error", d.get("code"), d.get("message", "")[:120])
                elif k == "live.state":
                    live["on"] = d["on"]
                    note("LIVE", d["on"], d.get("error"))
                elif k in ("say",):
                    note(k, d.get("text"))

        async def frames():
            n = 100
            while True:
                n += 1
                await ws.send(frame(n, rnd.choice(["white", "white", "black", "red", "blue"])))
                if rnd.random() < 0.8:
                    await send(ws, "media.frame.meta", seq=n, display=7)
                if rnd.random() < 0.7:
                    els = [
                        dict(n=1, role="button", title="Send", x=5, y=5, w=20, h=10),
                        dict(n=2, role="field", title="Name", value="", x=5, y=30, w=40, h=10),
                    ]
                    await send(ws, "ax.elements", table=f"t{n}", frame_seq=n, frame=[128, 96], elements=els)
                await asyncio.sleep(0.03 if quiet["calm"] else rnd.choice([0.03, 0.05, 0.05, 0.4]))

        read, feed = asyncio.create_task(reader()), asyncio.create_task(frames())
        try:
            for _ in range(rnd.randint(4, 14)):
                await asyncio.sleep(rnd.choice([0, 0.01, 0.05, 0.1, 0.3, 0.6]))
                if rnd.random() < 0.4:  # Live, in between
                    for m in models:
                        m.hush = False
                    what = rnd.random()
                    if what < 0.55:
                        quiet["since"] = None
                        note("USER live on")
                        await send(ws, "live.start", provider="fake:fixture", speak=rnd.random() < 0.5)
                    elif what < 0.75:
                        note("USER live off")
                        await stops("live.stop")
                    else:
                        quiet["since"] = None
                        note("USER talks to Live")
                        for _ in range(rnd.randint(1, 8)):  # the microphone goes on while Live connects
                            await ws.send(HEADER.pack(2, 0, 1) + b"\x00\x10\x00\xf0" * 240)
                    continue
                do = rnd.random()
                if do < 0.45:
                    text = rnd.choice(ASKS)
                    note("USER", text)
                    quiet["since"] = None
                    await send(ws, "input.text.append", text=text)
                elif do < 0.70:
                    scope = rnd.choice(["user-input", "escape"])
                    note("USER stop", scope)
                    before = s.serial
                    for m in models:  # the model says nothing more until the user does something again
                        m.hush = True
                    await stops("computer.input.nack", scope=scope, cmd_ids=[])
                    if rnd.random() < 0.25:
                        await stops("computer.input.nack", scope="escape", cmd_ids=[])
                    if rnd.random() < 0.7:
                        # Told by the server that it has stopped; then nothing may come.
                        for _ in range(400):
                            if not s.stopping and s.fresh_after is not None and s.current is None:
                                if not any(not m.q.empty() for m in models) and not (s.live and s.live.tasks):
                                    break
                            await asyncio.sleep(0.01)
                        await obeyed()
                        await asyncio.sleep(0.02)
                        quiet["since"] = time.monotonic()
                        note("stopped", before, s.serial)
                elif do < 0.80 and tasks:
                    tid, what = rnd.choice(list(tasks)), rnd.choice(["task.activate", "task.dismiss", "task.finish"])
                    note("USER", what, tid)
                    quiet["since"] = None
                    await send(ws, what, task_id=tid)
                elif do < 0.9:
                    held = rnd.choice([[], ["control"], ["shift"]])  # real names; "mouse_left" crashes main (#2582, #2600)
                    hold = rnd.choice([None, None, "a password field"])
                    note("USER state", held, hold)
                    more = {"frames_held": hold} if hold else {}
                    await send(ws, "client.state", held=held, frontmost_app="Notes", **more)
                elif do < 0.97:
                    note("USER speaks")
                    quiet["since"] = None
                    await ws.send(HEADER.pack(2, 0, 1) + b"\x00\x10\x00\xf0" * 40)
                    await send(ws, "input.audio.end")
                elif rnd.random() < 0.3:
                    note("GONE")
                    return seed, found, log
            # From here everybody answers at once: whatever runs must end.
            quiet["calm"] = planner.calm = True
            for m in models:
                m.calm = True
            note("CALM")
            await send(ws, "client.state", held=[], frontmost_app="Notes")
            if rnd.random() < 0.7:
                await stops("live.stop")
            await obeyed()
            end, idle = time.monotonic() + float(os.environ.get("CALM_S", "12")), 0
            while time.monotonic() < end and idle < 10:  # half a second with nothing going
                for m in models:  # also one that has only just connected
                    m.calm = True
                idle = 0 if s.turn_busy() else idle + 1
                await asyncio.sleep(0.05)
            await asyncio.sleep(0.6)
            here = s.live is not None
            if live["on"] != here:
                found.append(f"E: the client shows Live {live['on']}, the server has it {here}")
            left = [m for m in models if m.up and not m.shut and not (here and s.live.backend is m)]
            if left:
                found.append(f"E: {len(left)} Live models still connected")
            if s.turn_busy():
                found.append(f"B: still busy {round(time.monotonic() - t0, 1)} s, label {s.status}, pending {list(s.pending)}, stopping {s.stopping}, acting {s.acting}, job {s.job and not s.job.done()}, live {here}, tools {[t.get_coro().__qualname__ for t in (s.live.tasks if s.live else ())]}")
            if s.status not in ("Listening", "Paused"):
                found.append(f"B: label {s.status}")
            active = [t for t, state in tasks.items() if state in ("active", "queued")]
            if active and not s.turn_busy():
                found.append(f"B: the client still shows {active} as running")
            note("END", s.status, dict(tasks))
        finally:
            for t in (feed, read, *later):
                t.cancel()
            await asyncio.gather(feed, read, *later, return_exceptions=True)
    return seed, found, log


import contextvars

CURRENT = contextvars.ContextVar("seed")


def test_walks(monkeypatch, caplog):
    as_brain_host(monkeypatch, "windows")
    monkeypatch.setenv("OPENROUTER_API_KEY", "test-key")
    monkeypatch.setattr("freefall.brain.loop.acting", contextlib.nullcontext)  # many runs side by side here
    crashed = Session.task_crashed

    async def told(self, t, exc):
        print(f"WALK {CURRENT.get()} crash:", "".join(traceback.format_exception(exc)[-4:])[-900:])
        await crashed(self, t, exc)

    monkeypatch.setattr(Session, "task_crashed", told)
    real_request, real_receive = Session.request, Session.receive

    async def request(self, key, kind, timeout, **data):  # 30 s and 60 s of waiting are 1.5 s here
        return await real_request(self, key, kind, min(timeout, 1.5), **data)

    async def receive(self, msg):
        try:
            await real_receive(self, msg)
        except Exception as e:
            REFUSED.append((json.loads(msg)["type"] if isinstance(msg, str) else "bytes", f"{type(e).__name__}: {e}"))
            raise
        finally:
            kind = json.loads(msg)["type"] if isinstance(msg, str) else ""
            if kind in HANDLED[CURRENT.get()]:
                HANDLED[CURRENT.get()][kind] += 1

    if os.environ.get("CONTROL") == "stop":  # a stop that stops nothing: this test has to see it

        async def stop(self, notify=True):
            self.fresh_after, self.current = self.clock.now(), None
            if notify:
                await self.label("Paused")

        monkeypatch.setattr(Session, "stop", stop)
    monkeypatch.setattr(Session, "request", request)
    monkeypatch.setattr(Session, "receive", receive)
    monkeypatch.setattr("freefall.live.ProviderGrounder", Finder)

    def make(*a, **k):
        seed = CURRENT.get()
        return Talker(random.Random(seed * 100 + len(MODELS[seed])), MODELS[seed])

    monkeypatch.setattr("freefall.live.make_backend", make)
    if os.environ.get("CONTROL") == "live":  # Esc twice that leaves Live on: this test has to see it

        async def live_stop(self, notify=True, **_):
            if notify and self.live is not None:
                await self.emit("live.state", on=False, provider="fake:walk")

        monkeypatch.setattr(Session, "live_stop", live_stop)
    planners = {}
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planners[CURRENT.get()])
    monkeypatch.setattr("freefall.server.session.get_decider", lambda *_: FakeDecider({"step_done": 0.3, "risk": 0.0}))
    a, b = (int(x) for x in os.environ.get("SEEDS", "0-60").split("-"))
    mode = os.environ.get("WALK_MODE", "background")
    caught = []

    async def run():
        asyncio.get_running_loop().set_exception_handler(lambda loop, c: caught.append(c))
        base = set(asyncio.all_tasks())
        for at in range(a, b, 12):
            done = await asyncio.gather(
                *(asyncio.create_task(walk(n, planners, mode)) for n in range(at, min(at + 12, b))), return_exceptions=True
            )
            for r in done:
                if isinstance(r, BaseException):
                    print(f"WALK crashed: {type(r).__name__}: {r}")
                    continue
                seed, found, log = r
                errors = sorted({e[2] for e in log if e[1] == "error"})
                if found or os.environ.get("SHOW"):
                    print(f"WALK {seed}: {found} errors {errors}")
                    if True:
                        for e in log:
                            print("   ", *e)
                bad = [e for e in log if e[1] == "error" and e[2] in ("bad_event", "task")]
                TALLY.extend(e[2:] for e in bad)
        await asyncio.sleep(0.3)
        left = [t for t in asyncio.all_tasks() if t not in base]
        if left:
            print("WALK D: left running", [str(t.get_coro()) for t in left][:10])

    asyncio.run(run())
    from collections import Counter

    print("WALK errors told", Counter(TALLY).most_common(12))
    print("WALK refused", Counter(REFUSED).most_common(12))
    for c in caught[:10]:
        print("WALK C:", c.get("message"), repr(c.get("exception"))[:300])
    print("WALK log", Counter(r.getMessage()[:160] for r in caplog.records if r.levelno >= logging.WARNING).most_common(8))


HANDLED = {}
MODELS = {}
NOTES = {}
TALLY = []
REFUSED = []
