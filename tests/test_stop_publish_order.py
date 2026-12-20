"""A stopped task is published before the idle label, as a finished one is.

A client that waits for its own run (the CLI) reads the first idle label after
its task as the end of that run. When the planner already marked the task
done (`task done ID`) and the user then stops it, the client must see
`stopped` before `Paused` or `Listening`, or it reports the run as done.

The macOS client still halts on the idle label. That label now arrives just
after the task update instead of just before it.

Offline: an in-process Hub with a fake planner, no real input."""

import asyncio
import json
import sqlite3

import pytest

from freefall.providers.fake import FakeProvider
from test_server import ack, client, frame, send

IDLE = ("Paused", "Listening")


def planner(session, *, early_done, finish=False):
    turns = []

    class Planner(FakeProvider):
        async def stream(self, *a, **kw):
            turns.append(1)
            if finish and len(turns) > 1:
                yield 'done "ok"'
                return
            if early_done:
                yield f"task done {session['s'].current}\n"
            yield "click 4 6\n"
            if not finish:
                await asyncio.Future()  # still running when it is stopped

    return Planner


async def record(ws, events, stop):
    """Append (type, state or label) for every event until `stop` matches."""
    async with asyncio.timeout(3):
        while True:
            event = json.loads(await ws.recv())
            data = event["data"]
            events.append((event["type"], data.get("state") or data.get("label") or "", data))
            if stop(event["type"], data):
                return data


def order(events):
    return [(kind, value) for kind, value, _ in events if kind in ("task.updated", "computer.label.updated")]


def is_label(label):
    return lambda kind, data: kind == "computer.label.updated" and data["label"] == label


async def start_task(ws, events, monkeypatch, holder, **kw):
    cls = planner(holder, **kw)
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: cls())
    await send(ws, "input.text.append", text="search")
    command = (await record(ws, events, lambda kind, _: kind == "computer.commands"))["cmds"][0]
    return command


@pytest.mark.parametrize("early_done", [True, False])
@pytest.mark.parametrize("how", ["stop", "cancel"])
def test_a_stopped_task_is_published_before_the_idle_label(monkeypatch, how, early_done):
    async def run():
        async with client() as (ws, s):
            holder, events = {"s": s}, []
            await start_task(ws, events, monkeypatch, holder, early_done=early_done)
            before = len(events)
            if how == "stop":
                # Esc twice: Session.stop with notify, the client's Stop.
                await send(ws, "computer.input.nack", scope="escape", cmd_ids=[])
                await record(ws, events, is_label("Paused"))
            else:
                # Closing Live cancels a delegated job without Session.stop.
                s.job.cancel()
                await record(ws, events, is_label("Listening"))
            return order(events[:before]), order(events[before:]), s

    started, after, s = asyncio.run(run())
    if early_done:
        assert ("task.updated", "done") in started
    idle = "Paused" if how == "stop" else "Listening"
    assert after == [("task.updated", "stopped"), ("computer.label.updated", idle)]
    assert s.current is None


def test_normal_completion_order_is_unchanged(monkeypatch):
    async def run():
        async with client() as (ws, s):
            holder, events = {"s": s}, []
            command = await start_task(ws, events, monkeypatch, holder, early_done=False, finish=True)
            seq = 18
            while True:
                await ack(ws, command)
                # The next turn waits for a frame newer than the one it acted
                # on. Windows' SessionClock ticks every ~15.6 ms: wait a tick.
                await asyncio.sleep(0.02)
                await ws.send(frame(seq))
                seq += 1
                data = await record(
                    ws, events, lambda kind, data: kind == "computer.commands" or is_label("Listening")(kind, data)
                )
                if "cmds" not in data:
                    return order(events)
                command = data["cmds"][0]

    events = asyncio.run(run())
    done = events.index(("task.updated", "done"))
    assert events[done + 1 :] == [("computer.label.updated", "Listening")]
    assert not any(kind == "computer.label.updated" and value in IDLE for kind, value in events[:done])


@pytest.mark.parametrize("how", ["stop", "cancel"])
def test_the_idle_label_still_goes_out_when_publishing_fails(monkeypatch, how):
    # Clients clear their queue and release held input only on Paused or
    # Listening, and label() clears the session's held keys: a task store
    # error while publishing must not hold back the label.
    def locked():
        raise sqlite3.OperationalError("database is locked")

    async def run():
        async with client() as (ws, s):
            holder, events = {"s": s}, []
            await start_task(ws, events, monkeypatch, holder, early_done=True)
            s.held.add("shift")
            monkeypatch.setattr(s.tasks, "list", locked)
            if how == "stop":
                await send(ws, "computer.input.nack", scope="escape", cmd_ids=[])
                await record(ws, events, is_label("Paused"))
            else:
                s.job.cancel()
                await record(ws, events, is_label("Listening"))
                await asyncio.gather(s.job, return_exceptions=True)
            return s.status, set(s.held), s.current

    status, held, current = asyncio.run(run())
    assert status == ("Paused" if how == "stop" else "Listening")
    assert held == set() and current is None
