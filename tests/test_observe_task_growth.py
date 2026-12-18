"""MCP observe does not grow with every finished task.

observe answered with the screenshot plus every task the session had ever run,
each with up to ten notes. The store keeps the whole app session, and an MCP
agent calls observe on every step, so each observation grew with the history:
a long session paid for all of it every time, and a host that caps tool output
would eventually cut the reply off. observe now lists every active and queued
task and only the newest eight finished ones, with a count of the rest.
freefall_tasks and freefall_task_status still read the whole history.

Offline: an app Session (a fake connection that only collects what is sent)
with its own task store and one frame, no app, model, capture or input. A
Session without a connection is a local one, and its observe would start
capturing this machine's screen.
"""

from __future__ import annotations

import asyncio
import json
from unittest.mock import AsyncMock

import pytest

from freefall.config import Config
from freefall.server.session import Session
from freefall.types import Frame
from test_protocol_spec import FakeWS

NOTES = (
    "the invoice number is on the second page, top right",
    "saved under Finance, Suppliers, 2026 as asked",
    "filed",
)


def with_session(body):
    async def run():
        session = Session(Config(), ws=FakeWS())
        session.emit = AsyncMock()
        session.ring.push(Frame(b"\xff\xd8frame", 128, 96, 0.0))
        try:
            result = await body(session)
            assert session.capture is None  # nothing captured this machine's screen
            return result
        finally:
            await session.close()

    return asyncio.run(run())


def finish(session, n):
    """`n` finished tasks with three notes each, as a long session leaves them."""
    ids = []
    for i in range(n):
        t = session.tasks.add(f"file the invoice from supplier number {i}", activate=True)
        for text in NOTES:
            session.tasks.note_for(t.id, text)
        session.tasks.done(t.id)
        ids.append(t.id)
    return ids


async def observe_text(session):
    """The text part of freefall_observe: everything but the JPEG."""
    data = await session.call("observe")
    data.pop("jpeg")
    return data, len(json.dumps(data))


def test_observe_stops_growing_with_finished_tasks():
    async def body(session):
        finish(session, 8)
        _, at_8 = await observe_text(session)
        finish(session, 92)
        data, at_100 = await observe_text(session)
        return data, at_8, at_100

    data, at_8, at_100 = with_session(body)
    assert len(data["tasks"]) == 8 and data["tasks_omitted"] == 92
    assert at_100 < at_8 + 100, (at_8, at_100)  # only the numbers in the titles grew


def test_observe_keeps_the_newest_finished_tasks_in_order():
    async def body(session):
        ids = finish(session, 20)
        data, _ = await observe_text(session)
        return ids, data

    ids, data = with_session(body)
    assert [t["task_id"] for t in data["tasks"]] == ids[-8:]
    assert data["tasks_omitted"] == 12


def test_an_active_or_queued_task_is_always_listed():
    async def body(session):
        queued = session.tasks.add("an old request still waiting")
        active = session.tasks.add("the request running now", activate=True)
        ids = finish(session, 20)
        session.tasks.activate(active.id)
        data, _ = await observe_text(session)
        return queued.id, active.id, ids, data

    queued, active, ids, data = with_session(body)
    shown = {t["task_id"]: t["state"] for t in data["tasks"]}
    assert shown[queued] == "queued" and shown[active] == "active"
    assert [i for i in shown if i not in (queued, active)] == ids[-8:]
    assert data["tasks_omitted"] == 12


@pytest.mark.parametrize("event", ["task.finish", "task.dismiss"])
def test_a_task_that_finishes_late_is_kept_over_older_finishes(event):
    # Queued first, finished after eight newer tasks: it finished last, so
    # observe keeps it (in list order) and leaves out the oldest finish.
    async def body(session):
        late = session.tasks.add("an old request that waited")
        ids = finish(session, 8)
        await session.receive(json.dumps({"type": event, "data": {"task_id": late.id}}))
        data, _ = await observe_text(session)
        return late.id, ids, data

    late, ids, data = with_session(body)
    assert [t["task_id"] for t in data["tasks"]] == [late, *ids[1:]]
    assert data["tasks_omitted"] == 1
    assert data["tasks"][0]["outcome"] == ("completed" if event == "task.finish" else "stopped")


def test_finishes_in_one_clock_tick_keep_their_order(monkeypatch):
    # The history row id orders finishes, not the wall clock: with time
    # standing still, the task finished last is still the one kept.
    import freefall.tasks as store

    monkeypatch.setattr(store.time, "time", lambda: 1_000.0)

    async def body(session):
        late = session.tasks.add("an old request that waited")
        ids = finish(session, 8)
        session.tasks.done(late.id)
        data, _ = await observe_text(session)
        return late.id, ids, data

    late, ids, data = with_session(body)
    assert [t["task_id"] for t in data["tasks"]] == [late, *ids[1:]]


def test_a_question_waiting_for_the_user_is_always_listed():
    # A task that ended on a question (needs_input) is done in the store, but
    # the caller still has to bring the question back: observe keeps it.
    async def body(session):
        ids = finish(session, 1)
        session.asked.add(ids[0])
        later = finish(session, 20)
        data, _ = await observe_text(session)
        return ids[0], later, data, await session.call("task_status", id=ids[0])

    asked, later, data, status = with_session(body)
    assert [t["task_id"] for t in data["tasks"]] == [asked, *later[-8:]]
    assert data["tasks"][0]["outcome"] == "needs_input" and data["tasks_omitted"] == 12
    assert status["outcome"] == "needs_input" and status["notes"]


def test_a_stopped_task_is_finished_too():
    async def body(session):
        ids = finish(session, 10)
        session.stopped.add(ids[-1])
        data, _ = await observe_text(session)
        return ids, data

    ids, data = with_session(body)
    assert data["tasks"][-1]["task_id"] == ids[-1]
    assert data["tasks"][-1]["state"] == "stopped" and data["tasks"][-1]["outcome"] == "stopped"
    assert len(data["tasks"]) == 8 and data["tasks_omitted"] == 2


def test_a_short_session_lists_everything_as_before():
    async def body(session):
        ids = finish(session, 3)
        data, _ = await observe_text(session)
        return ids, data, await session.call("tasks")

    ids, data, everything = with_session(body)
    assert [t["task_id"] for t in data["tasks"]] == ids and data.get("tasks_omitted", 0) == 0
    assert data["tasks"] == everything  # same entries, same shape (describe_mcp)


def test_tasks_and_task_status_still_read_the_whole_history():
    async def body(session):
        ids = finish(session, 30)
        return ids, await session.call("tasks"), await session.call("task_status", id=ids[0])

    ids, everything, first = with_session(body)
    assert [t["task_id"] for t in everything] == ids
    assert first["task_id"] == ids[0] and first["outcome"] == "completed" and len(first["notes"]) == 3


def test_observe_still_carries_the_screen_label_and_mode():
    async def body(session):
        finish(session, 12)
        return await session.call("observe")

    data = with_session(body)
    assert data["jpeg"] and data["seq"] == 1 and data["mode"] and "label" in data
