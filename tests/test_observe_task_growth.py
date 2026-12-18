"""MCP observe does not grow with every finished task.

observe answered with the screenshot plus every task the session had ever run,
each with up to ten notes. The store keeps the whole app session, and an MCP
agent calls observe on every step, so each observation grew with the history:
a long session paid for all of it every time, and a host that caps tool output
would eventually cut the reply off. observe now lists every active and queued
task and only the newest eight finished ones, with a count of the rest.
freefall_tasks and freefall_task_status still read the whole history.

Offline: a Session with its own task store and one frame, no app, model,
capture or input.
"""

from __future__ import annotations

import asyncio
import json
from unittest.mock import AsyncMock

from freefall.config import Config
from freefall.server.session import Session
from freefall.types import Frame

NOTES = (
    "the invoice number is on the second page, top right",
    "saved under Finance, Suppliers, 2026 as asked",
    "filed",
)


def with_session(body):
    async def run():
        session = Session(Config())
        session.emit = AsyncMock()
        session.ring.push(Frame(b"\xff\xd8frame", 128, 96, 0.0))
        try:
            return await body(session)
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
