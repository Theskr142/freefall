"""A planner's `task activate ID` line makes another task active, but only
Session.start runs a task. When the run ends, however it ends, that task goes
back to the queue: it must not stay active with nothing running it, listed
as the current task to the app, to MCP and to later planner prompts. Fake
provider, Dry-run session, no real input."""

import asyncio
import json

from freefall.providers.fake import FakeProvider

from test_server import ack, client, send

REQUEST = "summarize this page for me"
LATER = "file the receipts"


async def updates(ws, title, state):
    """Ack every command and collect task.updated events until the task
    titled `title` reaches `state`."""
    seen = []
    async with asyncio.timeout(3):
        while True:
            event = json.loads(await ws.recv())
            d = event["data"]
            if event["type"] == "computer.commands":
                await ack(ws, d["cmds"][0])
            elif event["type"] == "task.updated":
                seen.append(d)
                if d["title"] == title and d["state"] == state:
                    return seen


async def queue_later(ws, s, planner):
    """A first run adds LATER to the queue: the model's task, never started."""
    planner.scripts = [f'task add "{LATER}"\ndone "ok"\n']
    await send(ws, "input.text.append", text="note what is left")
    await updates(ws, "note what is left", "done")
    later = next(t for t in s.tasks.list() if t.title == LATER)
    assert later.status == "queued" and s.tasks.active() is None
    return later


async def settle(s):
    if s.job is not None:
        await asyncio.gather(s.job, return_exceptions=True)
    await asyncio.sleep(0.05)


def requeued(s, later, seen):
    """LATER is back in the queue everywhere, and nothing runs it."""
    assert s.tasks.get(later.id).status == "queued"
    assert s.tasks.active() is None
    assert s.current is None and (s.job is None or s.job.done())
    last = [d for d in seen if d["task_id"] == later.id][-1]
    assert last["state"] == "queued"
    assert s.describe_mcp(s.tasks.get(later.id))["state"] == "queued"
    assert s.describe_mcp(s.tasks.get(later.id))["outcome"] is None


def test_a_task_the_planner_activates_is_queued_when_the_run_ends(monkeypatch):
    planner = FakeProvider(script='done "ok"\n')
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)

    async def run():
        async with client() as (ws, s):
            later = await queue_later(ws, s, planner)
            planner.scripts = [f'task activate {later.id}\ndone "ok"\n']
            await send(ws, "input.text.append", text=REQUEST)
            seen = await updates(ws, REQUEST, "done")
            await settle(s)
            mine = next(t for t in s.tasks.list() if t.title == REQUEST)
            assert s.tasks.get(mine.id).status == "done"
            requeued(s, later, seen)
            # The next request's prompt does not list it as the active task.
            planner.scripts = ['done "ok"\n']
            planner.calls.clear()
            await send(ws, "input.text.append", text="and close the window")
            await updates(ws, "and close the window", "done")
            await settle(s)
            assert s.tasks.get(later.id).status == "queued"

    asyncio.run(run())


def test_a_failed_run_also_queues_it(monkeypatch):
    planner = FakeProvider(script='done "ok"\n')
    providers = [planner]
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: providers[-1])

    class Crashing(FakeProvider):
        """Writes the line, then the provider fails mid-reply."""

        target = 0

        async def stream(self, *a, **kw):
            yield f"task activate {self.target}\n"
            await asyncio.sleep(0.2)  # the line runs first
            raise RuntimeError("provider went away")

    async def run():
        async with client() as (ws, s):
            later = await queue_later(ws, s, planner)
            crashing = Crashing()
            crashing.target = later.id
            providers.append(crashing)
            await send(ws, "input.text.append", text=REQUEST)
            seen = await updates(ws, REQUEST, "stopped")
            await settle(s)
            requeued(s, later, seen)

    asyncio.run(run())


def test_a_stopped_run_also_queues_it(monkeypatch):
    planner = FakeProvider(script='done "ok"\n')
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)

    async def run():
        async with client() as (ws, s):
            later = await queue_later(ws, s, planner)
            planner.scripts = [f'task activate {later.id}\nclick 10 10\ndone "ok"\n']
            await send(ws, "input.text.append", text=REQUEST)
            seen = []
            async with asyncio.timeout(3):
                while True:  # the click waits for an ack that never comes
                    event = json.loads(await ws.recv())
                    if event["type"] == "task.updated":
                        seen.append(event["data"])
                    if event["type"] == "computer.commands":
                        break
            assert s.tasks.get(later.id).status == "active"
            await s.stop()
            await settle(s)
            # Stop publishes every changed task at once, in id order.
            seen += await updates(ws, REQUEST, "stopped")
            requeued(s, later, seen)
            mine = next(t for t in s.tasks.list() if t.title == REQUEST)
            assert s.describe(s.tasks.get(mine.id))["state"] == "stopped"

    asyncio.run(run())


def test_controls_user_activation_runs_and_task_add_leaves_nothing_active(monkeypatch):
    planner = FakeProvider(script='done "ok"\n')
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)

    async def run():
        async with client() as (ws, s):
            later = await queue_later(ws, s, planner)
            # The user re-activates it from the list: it runs and closes.
            planner.scripts = ['done "filed"\n']
            await send(ws, "task.activate", task_id=later.id)
            await updates(ws, LATER, "done")
            await settle(s)
            assert s.tasks.get(later.id).status == "done"
            assert s.tasks.active() is None
            # The planner activating its own task changes nothing. Task ids
            # come from one counter: the next request gets the next id.
            own = max(t.id for t in s.tasks.list()) + 1
            planner.scripts = [f'task activate {own}\ndone "ok"\n']
            await send(ws, "input.text.append", text=REQUEST)
            await updates(ws, REQUEST, "done")
            await settle(s)
            mine = next(t for t in s.tasks.list() if t.title == REQUEST)
            assert mine.id == own
            assert s.tasks.get(mine.id).status == "done" and s.tasks.active() is None
            assert s.tasks.get(later.id).status == "done"

    asyncio.run(run())
