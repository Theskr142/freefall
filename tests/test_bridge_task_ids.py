"""MCP task ids from the bridge's own session stay unique.

With no app connected, the MCP bridge answers from a dry-run session of its
own. That session counted task ids from 1, and the bridge starts a new one
after the app answered a call, and in every new MCP server process. So the
next local task got id 1 again, and a client polling the id of a task that
had exited got the next task's status instead: first `active`, then
`completed`. The tool says an unknown id never answers for another task.
#1039 and #1159 fixed this for app sessions; the bridge now keeps one counter
from the same per-process blocks for all of its local sessions.

Offline: one Hub, the real Bridge, the brain's control port replaced by an
in-memory connection to Hub.control. Tasks are seeded directly. No capture,
input or model.
"""

import asyncio

import pytest

import freefall.mcp as mcp
from freefall.config import Config
from test_task_ids_across_sessions import app_session, hub
from ws_test_server import socket_dir


class _Out:
    def __init__(self):
        self.out = b""

    def write(self, data):
        self.out += data

    async def drain(self):
        pass

    def close(self):
        pass


class _Port:
    """The brain's control port as the bridge sees it: one request line in,
    Hub.control's reply line out."""

    def __init__(self, h):
        self.h = h
        self.reader = asyncio.StreamReader()
        self.sent = b""

    def write(self, data):
        self.sent += data

    async def drain(self):
        r = asyncio.StreamReader()
        r.feed_data(self.sent)
        r.feed_eof()
        w = _Out()
        await self.h.control(r, w)
        self.reader.feed_data(w.out)
        self.reader.feed_eof()

    def close(self):
        pass


@pytest.fixture
def bridge_to(monkeypatch):
    """A Bridge whose brain connection goes to `h`, on every platform."""
    monkeypatch.setattr(mcp, "load_config", lambda: Config(provider="fake", decider="fake", stt="fake:search"))
    monkeypatch.setenv("FREEFALL_PORT", "8765")
    ours = mcp.socket_path(8765)
    brains = []
    real_unix = getattr(asyncio, "open_unix_connection", None)  # not on Windows

    async def unix(path, *args, **kwargs):
        if path == ours:
            port = _Port(brains[-1])
            return port.reader, port
        return await real_unix(path, *args, **kwargs)

    if real_unix is not None:
        monkeypatch.setattr(mcp.asyncio, "open_unix_connection", unix)

    def make(h):
        brains.append(h)
        b = mcp.Bridge()

        async def windows(path):
            port = _Port(h)
            return port.reader, port, None

        b._open_windows = windows
        return b

    return make


async def status(b, task_id):
    try:
        return await b.call("task_status", id=task_id)
    except ValueError as exc:
        return {"error": str(exc)}


def answers_only_for_itself(seen, first_id):
    """The old id gives the first task's own record, or unknown."""
    if "error" in seen:
        return "unknown task" in seen["error"]
    return seen["task_id"] == first_id and seen["state"] == "done" and seen["outcome"] == "completed"


@pytest.mark.parametrize("between", ["same local session", "app answered once", "mcp server restart"])
def test_an_exited_local_task_id_never_answers_for_the_next_task(bridge_to, between):
    async def run():
        h = hub()
        with socket_dir() as tmp:
            b = bridge_to(h)
            # No app connected: the brain says so and the bridge runs its own dry-run session.
            assert await b.call("tasks") == []
            first = b.local.tasks.add("Open the report", activate=True)
            b.local.tasks.done(first.id)
            assert (await status(b, first.id))["outcome"] == "completed"

            if between == "app answered once":
                async with app_session(h, tmp, "app"):
                    assert await b.call("tasks") == []  # the app answers: the bridge drops its own session
                    assert b.local is None
                    # While the app is connected, the local id is not one of its tasks.
                    assert "unknown task" in (await status(b, first.id)).get("error", "")
            elif between == "mcp server restart":
                await b.close()
                b = bridge_to(h)  # a new MCP server: a new Bridge

            await b.call("tasks")  # still no app: a local session again
            nxt = b.local.tasks.add("Open the report", activate=True)  # same title
            during = await status(b, first.id)
            mine = await status(b, nxt.id)
            unknown = await status(b, 987_654_321)
            b.local.tasks.done(nxt.id)
            after = await status(b, first.id)
            await b.close()
            return first.id, nxt.id, during, mine, unknown, after

    first_id, next_id, during, mine, unknown, after = asyncio.run(run())
    assert next_id != first_id
    assert answers_only_for_itself(during, first_id), during
    assert answers_only_for_itself(after, first_id), after
    assert mine["task_id"] == next_id and mine["state"] == "active"
    assert "unknown task" in unknown["error"]


def test_local_ids_keep_counting_across_many_app_answers(bridge_to):
    async def run():
        h = hub()
        ids = []
        with socket_dir() as tmp:
            b = bridge_to(h)
            for i in range(5):
                await b.call("tasks")
                ids.append(b.local.tasks.add(f"task {i}", activate=True).id)
                async with app_session(h, tmp, f"app{i}"):
                    await b.call("tasks")  # the app answers: the local session goes
            await b.close()
        return ids

    ids = asyncio.run(run())
    assert len(set(ids)) == len(ids) and ids == sorted(ids), ids


def test_two_bridges_in_one_process_hand_out_different_ids(bridge_to):
    async def run():
        h = hub()
        out = []
        for _ in range(2):
            b = bridge_to(h)
            await b.call("tasks")
            out.append(b.local.tasks.add("Open the report", activate=True).id)
            await b.close()
        return out

    a, b = asyncio.run(run())
    assert a != b
