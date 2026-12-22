"""Two stops can overlap: the app's Esc twice and, in a task of its own, an MCP
(or Live) stop. Both wait for the same cancelled job. The first to finish lets
the socket loop start the request queued behind the Esc. The second used to
close whatever request was current by then: it marked that new request stopped
and done without cancelling its job, so its commands still went out while the
task list said stopped, and the planner then stored a second copy of it.

A stop now closes only the request that was current when it began, by its
run (the task and the job running it), and only if that run is still current,
and does not put "Paused" over a newer request's labels. The request behind
the Esc can re-activate the task the Esc just stopped: same task, new run.

The turn a stop holds belongs to that run too. A stop of an older run that
finishes late never ends a newer run's stop, and no request starts before the
stop's Paused label and task update are out.

The real Session.start, Session.stop and Session.call("stop"), with a
stand-in planner and no app connection, model, network or real input. The
cancelled job lets go only when the test says so, as a run that moves the
mouse back before releasing a held button does.
"""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from brain_host import as_brain_host

from freefall.brain import RunResult
from freefall.config import Config
from freefall.server.session import Session

BUSY = "busy, stop the active task first"


class Planner:
    """The brain Session.start builds. Each run waits for its title's gate. A
    cancelled run lets go only once `let_go` is set."""

    def __init__(self, world):
        self.world = world
        self.cfg = SimpleNamespace(guide=False)
        self.said, self.confirmed, self.hints, self.private_hints = [], [], [], []

    async def run(self, title):
        self.world.ran.append(title)
        try:
            await self.world.gates[title].wait()
        except asyncio.CancelledError:
            await self.world.let_go.wait()
            raise
        return RunResult("done", summary=f"{title} done")


class World:
    def __init__(self, monkeypatch):
        monkeypatch.setenv("OPENAI_API_KEY", "test-key")  # a task's start checks that one is set
        self.gates = {title: asyncio.Event() for title in "ABC"}
        self.let_go = asyncio.Event()
        self.ran = []
        self.labels = []  # (label, title of the current task when it was sent)
        s = self.session = Session(Config(provider="openai:gpt-6-luna", decider="fake"))
        s.emit = AsyncMock()
        s.fresh = AsyncMock()
        s.brain = lambda *a, **kw: Planner(self)
        real_label = s.label

        async def label(value):
            self.labels.append((value, self.title(s.current)))
            await real_label(value)

        s.label = label

    def title(self, task_id):
        return self.session.tasks.get(task_id).title if task_id is not None else None

    async def a_running(self):
        await self.session.start("A")
        while "A" not in self.ran:
            await asyncio.sleep(0)

    def states(self):
        s = self.session
        return [(t.title, t.status, t.id in s.stopped) for t in s.tasks.list()]

    async def b_finishes(self):
        self.gates["B"].set()
        await self.session.job
        await asyncio.sleep(0)


def run(coro):
    return asyncio.run(asyncio.wait_for(coro, 10))


async def esc_then_b(w):
    """The socket loop: the app's stop, then the request queued behind it,
    with nothing between them, as when the request's event is already there."""
    await w.session.stop()
    return await w.session.start("B")


async def overlapping(w):
    """A runs; the app's stop begins, then an MCP stop while the first still
    waits for A to let go; then A lets go."""
    await w.a_running()
    app = asyncio.create_task(esc_then_b(w))
    await asyncio.sleep(0)
    mcp = asyncio.create_task(w.session.call("stop"))
    await asyncio.sleep(0)
    assert w.session.stopping and not app.done() and not mcp.done()
    w.let_go.set()
    b = await app
    assert await mcp == {"stopped": True}
    return b


def test_an_overlapping_stop_leaves_the_next_request_running(monkeypatch):
    async def go():
        w = World(monkeypatch)
        b = await overlapping(w)
        s = w.session
        # B is the current request with its own job; the second stop did not close it.
        running = (w.title(s.current), s.job is not None and not s.job.done(), s.current in s.stopped)
        await w.b_finishes()
        return b, running, w.states(), w.ran

    b, running, states, ran = run(go())
    assert b["title"] == "B"
    assert running == ("B", True, False)
    # A stopped; B ran to its end and is done, not stopped; one stored task each.
    assert states == [("A", "done", True), ("B", "done", False)]
    assert ran == ["A", "B"]


def test_the_first_stop_ending_opens_no_window_for_a_third_start(monkeypatch):
    """The stopping flag clears when the first stop ends, as before. The
    request started then holds the turn, so a third start is refused busy
    until it ends, and the second stop did not hand the turn back."""

    async def go():
        w = World(monkeypatch)
        await overlapping(w)
        s = w.session
        with pytest.raises(ValueError, match=BUSY):
            await s.start("C")
        await w.b_finishes()
        c = await s.start("C")
        w.gates["C"].set()
        await s.job
        return c, w.states()

    c, states = run(go())
    assert c["title"] == "C"
    assert [title for title, _, _ in states] == ["A", "B", "C"]


def test_an_overlapping_stop_does_not_label_the_next_request_paused(monkeypatch):
    async def go():
        w = World(monkeypatch)
        await overlapping(w)
        await asyncio.sleep(0)
        labels = list(w.labels)
        await w.b_finishes()
        return labels

    labels = run(go())
    # The first stop's Paused (nothing current), then B's own label; no Paused while B is current.
    assert ("Paused", None) in labels
    assert ("Paused", "B") not in labels
    assert ("Thinking", "B") in labels


async def esc_then_reactivate(w, key):
    """The socket loop: the app's stop, then a task.activate of that same task
    from the app's task list (Session.receive starts it with its key)."""
    await w.session.stop()
    return await w.session.start("A", key=key)


def test_an_overlapping_stop_leaves_the_stopped_task_running_again(monkeypatch):
    """The request behind the app's stop re-activates A, the task that stop
    just closed: A is current again with a new job. The MCP stop began for A's
    earlier run, so it neither closes this run nor labels it Paused."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        a = s.current
        app = asyncio.create_task(esc_then_reactivate(w, a))
        await asyncio.sleep(0)
        mcp = asyncio.create_task(s.call("stop"))
        await asyncio.sleep(0)
        assert s.stopping and not app.done() and not mcp.done()
        w.let_go.set()
        assert (await app)["title"] == "A"
        assert await mcp == {"stopped": True}
        await asyncio.sleep(0)
        running = (s.current == a, s.job is not None and not s.job.done(), a in s.stopped)
        labels = list(w.labels)
        w.gates["A"].set()
        await s.job
        await asyncio.sleep(0)
        return running, labels, w.states(), w.ran

    running, labels, states, ran = run(go())
    assert running == (True, True, False)
    # Only the first stop's Paused, with nothing current; then A's own label.
    assert [label for label, _ in labels].count("Paused") == 1 and ("Paused", None) in labels
    assert ("Thinking", "A") in labels
    # One stored task, run twice: the second run ended done, not stopped.
    assert states == [("A", "done", False)]
    assert ran == ["A", "A"]


# ------------------------------------------- a stop cancelled while it finishes
class Live:
    """Live's tool calls, as Session.stop sees them: one act tool runs, and
    once cancelled lets go only when `tool_let_go` is set, as a reply held by
    a stalled provider socket does (stop waits for it briefly)."""

    def __init__(self):
        self.tool_let_go = asyncio.Event()
        self.tool = asyncio.create_task(self._act())

    async def _act(self):
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            await self.tool_let_go.wait()
            raise

    def cancel_tools(self):
        self.tool.cancel()
        return [self.tool]


async def stop_still_finishing(w):
    """A runs with a Live tool call; the Live `task stop` call (its own task)
    stops it. A's job ends, and the stop still waits for the act tool."""
    s = w.session
    s.live = Live()
    await w.a_running()
    job = s.job
    stop = asyncio.create_task(s.call("stop"))
    await asyncio.sleep(0)
    w.let_go.set()
    await asyncio.gather(job, return_exceptions=True)
    await asyncio.sleep(0)
    assert job.done() and s.stopping and not stop.done()
    return stop


def test_a_stop_cancelled_while_it_finishes_still_closes_its_request(monkeypatch):
    """Live cancels the `task stop` call (tool_cancel) after A's job ended:
    A is stopped and done, nothing is current, and the app is told so."""

    async def go():
        w = World(monkeypatch)
        stop = await stop_still_finishing(w)
        s = w.session
        published = []  # the task list each publish would send the app
        s.publish_tasks = AsyncMock(side_effect=lambda *a, **kw: published.append(w.states()))
        stop.cancel()
        with pytest.raises(asyncio.CancelledError):
            await stop
        s.live.tool_let_go.set()
        return w.states(), s.current, s.stopping, w.labels[-1], published

    states, current, stopping, last, published = run(go())
    assert states == [("A", "done", True)] and current is None and not stopping
    assert last == ("Paused", None) and published == [[("A", "done", True)]]


def test_after_a_cancelled_stop_the_next_request_leaves_the_stopped_one_alone(monkeypatch):
    """B starts after the cancelled stop and is stopped as usual: A stays
    stopped and done all along, never back in the queue."""

    async def go():
        w = World(monkeypatch)
        stop = await stop_still_finishing(w)
        stop.cancel()
        await asyncio.gather(stop, return_exceptions=True)
        s = w.session
        s.live.tool_let_go.set()
        s.live = None
        await s.start("B")
        while "B" not in w.ran:
            await asyncio.sleep(0)
        during = w.states()
        await s.call("stop")
        return during, w.states(), w.ran

    during, after, ran = run(go())
    assert during == [("A", "done", True), ("B", "active", False)]
    assert after == [("A", "done", True), ("B", "done", True)]
    assert ran == ["A", "B"]


def test_a_stop_cancelled_before_the_job_lets_go_closes_it_once(monkeypatch):
    """Live cancels the `task stop` call while A's job is still letting go:
    A ends stopped and done once, and the job ending later changes nothing."""

    async def go():
        w = World(monkeypatch)
        s = w.session
        s.live = Live()
        await w.a_running()
        job = s.job
        stop = asyncio.create_task(s.call("stop"))
        await asyncio.sleep(0)
        assert not job.done() and s.stopping
        stop.cancel()
        await asyncio.gather(stop, return_exceptions=True)
        closed = (w.states(), s.current, s.stopping)
        w.let_go.set()
        s.live.tool_let_go.set()
        await asyncio.gather(job, return_exceptions=True)
        await asyncio.sleep(0)
        return closed, w.states(), s.current

    closed, after, current = run(go())
    assert closed == ([("A", "done", True)], None, False)
    assert after == [("A", "done", True)] and current is None


def test_control_cancelling_the_other_tool_call_leaves_the_stop_to_finish(monkeypatch):
    """tool_cancel for a different call (the act tool, already cancelled by
    the stop): the stop finishes on its own and closes A, as before."""

    async def go():
        w = World(monkeypatch)
        stop = await stop_still_finishing(w)
        s = w.session
        s.live.tool.cancel()
        s.live.tool_let_go.set()
        assert await stop == {"stopped": True}
        return w.states(), s.current, w.labels[-1]

    states, current, last = run(go())
    assert states == [("A", "done", True)] and current is None
    assert last == ("Paused", None)


def test_control_a_cancel_after_the_stop_returned_changes_nothing(monkeypatch):
    async def go():
        w = World(monkeypatch)
        stop = await stop_still_finishing(w)
        w.session.live.tool_let_go.set()
        assert await stop == {"stopped": True}
        stop.cancel()  # tool_cancel for a call that already replied
        await asyncio.sleep(0)
        return w.states(), w.session.current

    assert run(go()) == ([("A", "done", True)], None)


# ------------------------------------------------------------------- controls
def test_control_one_stop_then_the_next_request(monkeypatch):
    async def go():
        w = World(monkeypatch)
        await w.a_running()
        app = asyncio.create_task(esc_then_b(w))
        await asyncio.sleep(0)
        w.let_go.set()
        await app
        await w.b_finishes()
        return w.states(), w.labels

    states, labels = run(go())
    assert states == [("A", "done", True), ("B", "done", False)]
    assert ("Paused", None) in labels


def test_control_two_stops_one_after_the_other(monkeypatch):
    async def go():
        w = World(monkeypatch)
        await w.a_running()
        w.let_go.set()
        await w.session.stop()
        assert await w.session.call("stop") == {"stopped": True}  # an idle session: nothing to close
        await w.session.start("B")
        await w.b_finishes()
        return w.states()

    assert run(go()) == [("A", "done", True), ("B", "done", False)]


def test_control_the_mcp_stop_first(monkeypatch):
    """The MCP stop starts first and closes A; the app's stop, still waiting,
    finds nothing of its own to close and the request behind it starts."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        mcp = asyncio.create_task(w.session.call("stop"))
        await asyncio.sleep(0)
        app = asyncio.create_task(esc_then_b(w))
        await asyncio.sleep(0)
        w.let_go.set()
        assert await mcp == {"stopped": True}
        await app
        await w.b_finishes()
        return w.states()

    assert run(go()) == [("A", "done", True), ("B", "done", False)]


def test_control_a_stop_still_stops_the_request_it_was_for(monkeypatch):
    """A stop with no other stop around closes its request and labels Paused, as before."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        w.let_go.set()
        await w.session.call("stop")
        return w.states(), w.session.current, w.labels[-1]

    states, current, last = run(go())
    assert states == [("A", "done", True)] and current is None
    assert last == ("Paused", None)


# ------------------------------------- the stop gate belongs to the run it stops
# One stop at a time holds the turn: the first stop of a run sets the gate and
# the first stop of that run to finish closes the run, sends the notice and
# opens the gate. A stop of an older run that finishes late never opens the gate
# of a newer run's stop, and no request starts before the notice is out. A start
# in that window gets the usual busy answer; after every path the next starts.


async def next_request_runs(w, title):
    """Admission is open again: `title` starts and runs to its end."""
    s = w.session
    await s.start(title)
    while title not in w.ran:
        await asyncio.sleep(0)
    w.gates[title].set()
    await s.job
    assert not s.turn_busy()


def terminal(emit):
    """The stopped task updates and idle labels a stop sent, in order."""
    out = []
    for call in emit.await_args_list:
        if call.args[0] == "task.updated" and call.kwargs.get("state") == "stopped":
            out.append("stopped")
        elif call.args[0] == "computer.label.updated" and call.kwargs.get("label") in ("Paused", "Listening"):
            out.append(call.kwargs["label"])
    return out


@pytest.mark.parametrize("platform", ["windows", "macos", "linux"])
def test_an_older_stop_finishing_late_keeps_the_next_runs_stop_closed(monkeypatch, platform):
    """A's first stop ends while A's second stop still waits for an old Live
    tool. B starts and B's own stop waits for a new tool. A's second stop then
    finishes: B's stop still holds the turn, so C is refused busy and B is not
    left current while C runs."""

    async def go():
        as_brain_host(monkeypatch, platform)
        w = World(monkeypatch)
        s = w.session
        s.platform = platform
        await w.a_running()
        first = asyncio.create_task(s.stop())
        await asyncio.sleep(0)
        old = s.live = Live()
        await asyncio.sleep(0)
        late = asyncio.create_task(s.call("stop"))
        await asyncio.sleep(0)
        w.let_go.set()
        await first
        assert not late.done()
        s.live = None
        await s.start("B")
        while "B" not in w.ran:
            await asyncio.sleep(0)
        new = s.live = Live()
        await asyncio.sleep(0)
        job = s.job
        b_stop = asyncio.create_task(s.call("stop"))
        await asyncio.gather(job, return_exceptions=True)
        await asyncio.sleep(0)
        assert s.stopping and not b_stop.done()
        old.tool_let_go.set()
        try:
            assert await late == {"stopped": True}
            assert s.turn_busy() and not b_stop.done() and w.title(s.current) == "B"
            with pytest.raises(ValueError, match=BUSY):
                await s.start("C")
        finally:
            new.tool_let_go.set()
            await b_stop
        assert w.states() == [("A", "done", True), ("B", "done", True)]
        s.live = None
        await next_request_runs(w, "C")

    run(go())


@pytest.mark.parametrize("same", [True, False], ids=["same_task", "new_task"])
def test_no_request_starts_while_the_stopped_update_is_being_sent(monkeypatch, same):
    """The stop has closed A and is sending the task update: a start, of A
    again or of a new task, is refused busy until that send is done."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        key = s.current
        held, release = asyncio.Event(), asyncio.Event()
        publish = s.publish_tasks

        async def publish_tasks(*args, **kwargs):
            if s.current is None and not held.is_set():
                held.set()
                await release.wait()
            await publish(*args, **kwargs)

        s.publish_tasks = publish_tasks
        w.let_go.set()
        stop = asyncio.create_task(s.stop())
        await held.wait()
        try:
            with pytest.raises(ValueError, match=BUSY):
                await (s.start("A", key=key) if same else s.start("B"))
            assert s.turn_busy()
        finally:
            release.set()
            await stop
        assert not s.turn_busy()
        await next_request_runs(w, "C")

    run(go())


@pytest.mark.parametrize("phase", ["Paused", "stopped"])
def test_a_stop_joining_the_notice_waits_for_it(monkeypatch, phase):
    """A socket Stop that arrives while the first stop sends its notice
    returns only once the notice is out (the socket may start the next
    request at once), and adds no second Paused."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        s.ws = object()
        held, release = asyncio.Event(), asyncio.Event()

        async def emit(kind, **data):
            if (data.get("state") or data.get("label")) == phase and not held.is_set():
                held.set()
                await release.wait()

        s.emit = AsyncMock(side_effect=emit)
        w.let_go.set()
        stop = asyncio.create_task(s.stop())
        await held.wait()
        follower = asyncio.create_task(s.stop())
        try:
            await asyncio.sleep(0)
            assert not follower.done() and s.turn_busy()
            with pytest.raises(ValueError, match=BUSY):
                await s.start("B")
        finally:
            release.set()
            await asyncio.gather(stop, follower)
        assert sorted(terminal(s.emit)) == ["Paused", "stopped"]
        await next_request_runs(w, "B")

    run(go())


def test_a_silent_stop_joining_the_notice_returns_at_once(monkeypatch):
    """Session close and the frame guard stop silently: they do not wait for
    another stop's notice, and that notice still opens the turn."""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        held, release = asyncio.Event(), asyncio.Event()
        publish = s.publish_tasks

        async def publish_tasks(*args, **kwargs):
            if s.current is None and not held.is_set():
                held.set()
                await release.wait()
            await publish(*args, **kwargs)

        s.publish_tasks = publish_tasks
        w.let_go.set()
        stop = asyncio.create_task(s.stop())
        await held.wait()
        try:
            await s.stop(False)
            assert s.turn_busy() and not stop.done()
        finally:
            release.set()
            await stop
        await next_request_runs(w, "B")

    run(go())


def test_the_guard_finishing_first_keeps_the_explicit_stops_notice(monkeypatch):
    """An explicit Live stop waits for a tool when the frame guard's silent
    stop of the same run finishes first: the app is still told, once."""

    async def go():
        w = World(monkeypatch)
        s = w.session
        explicit = await stop_still_finishing(w)
        live = s.live
        live.close = AsyncMock()
        live.backend = SimpleNamespace(name="fake")
        s.frame_guard = SimpleNamespace(tripped="test")
        s.ws = object()
        s.emit.reset_mock()
        try:
            await s.stop_for_guard()
            assert not explicit.done()
        finally:
            live.tool_let_go.set()
            await explicit
        assert sorted(terminal(s.emit)) == ["Paused", "stopped"]
        s.live = None
        await next_request_runs(w, "B")

    run(go())


# Paired controls: the notice failing or the stop being cancelled while it sends,
# and the idle label over a newer request. Order-free, so they hold with #1346 too.


@pytest.mark.parametrize("fails", ["Paused", "stopped"])
def test_control_a_failed_notice_still_opens_the_turn(monkeypatch, fails):
    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        s.ws = object()

        async def emit(kind, **data):
            if (data.get("state") or data.get("label")) == fails:
                raise OSError("synthetic client closed")

        s.emit = AsyncMock(side_effect=emit)
        w.let_go.set()
        with pytest.raises(OSError):
            await s.stop()
        assert w.states() == [("A", "done", True)] and s.current is None
        assert not s.turn_busy()
        s.emit = AsyncMock()
        await next_request_runs(w, "B")

    run(go())


@pytest.mark.parametrize("blocked", ["Paused", "stopped"])
def test_control_cancelling_the_stop_while_it_sends_still_sends_both(monkeypatch, blocked):
    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        s.ws = object()
        sending, release = asyncio.Event(), asyncio.Event()

        async def emit(kind, **data):
            if (data.get("state") or data.get("label")) == blocked and not sending.is_set():
                sending.set()
                await release.wait()

        s.emit = AsyncMock(side_effect=emit)
        w.let_go.set()
        stop = asyncio.create_task(s.stop())
        await sending.wait()
        try:
            stop.cancel()
            await asyncio.sleep(0)
            stop.cancel()
            await asyncio.sleep(0)
            assert s.turn_busy()
            with pytest.raises(ValueError, match=BUSY):
                await s.start("B")
        finally:
            release.set()
            with pytest.raises(asyncio.CancelledError):
                await stop
        assert sorted(terminal(s.emit)) == ["Paused", "stopped"]
        assert not s.turn_busy()
        await next_request_runs(w, "B")

    run(go())


@pytest.mark.parametrize("cancel_late", [False, True], ids=["late_finishes", "late_cancelled"])
def test_control_a_late_stop_never_sends_idle_over_the_next_run(monkeypatch, cancel_late):
    """A's late stop finishes, or is cancelled, while B's own stop waits: it
    sends no second Paused and does not open B's stop."""

    async def go():
        w = World(monkeypatch)
        s = w.session
        late = await stop_still_finishing(w)
        old, s.live = s.live, None
        await s.stop()
        assert w.labels.count(("Paused", None)) == 1
        await s.start("B")
        while "B" not in w.ran:
            await asyncio.sleep(0)
        new = s.live = Live()
        await asyncio.sleep(0)
        job = s.job
        b_stop = asyncio.create_task(s.stop())
        await asyncio.gather(job, return_exceptions=True)
        try:
            assert s.stopping and not b_stop.done()
            if cancel_late:
                late.cancel()
            old.tool_let_go.set()
            if cancel_late:
                with pytest.raises(asyncio.CancelledError):
                    await late
            else:
                assert await late == {"stopped": True}
            assert s.turn_busy() and not b_stop.done() and w.title(s.current) == "B"
            assert w.labels.count(("Paused", None)) == 1
        finally:
            new.tool_let_go.set()
            await b_stop
        assert w.labels.count(("Paused", None)) == 2
        assert w.states() == [("A", "done", True), ("B", "done", True)]
        s.live = None
        await next_request_runs(w, "C")

    run(go())


@pytest.mark.parametrize("platform", ["windows", "macos", "linux"])
def test_control_a_held_notice_leaves_no_idle_label_over_the_next_run(monkeypatch, platform):
    """While the stop's task update is held, the next request is refused, so
    the stop's idle label can never land on that request's Thinking or clear
    its held keys (the native clients release input on an idle label)."""

    async def go():
        as_brain_host(monkeypatch, platform)
        w = World(monkeypatch)
        s = w.session
        s.platform = platform
        await w.a_running()
        held, release = asyncio.Event(), asyncio.Event()

        async def publish_tasks(*args, **kwargs):
            if s.current is None and not held.is_set():
                held.set()
                await release.wait()

        s.publish_tasks = publish_tasks
        w.let_go.set()
        stop = asyncio.create_task(s.stop())
        await held.wait()
        try:
            with pytest.raises(ValueError, match=BUSY):
                await s.start("B")
        finally:
            release.set()
            await stop
        await s.start("B")
        while "B" not in w.ran:
            await asyncio.sleep(0)
        s.held.add("shift")
        await asyncio.sleep(0)
        assert (s.status, set(s.held)) == ("Thinking", {"shift"})
        assert w.labels[-1] == ("Thinking", "B")
        w.gates["B"].set()
        await s.job

    run(go())


class FailingLive:
    """A Live session whose tool cleanup fails when a stop enters it."""

    def cancel_tools(self):
        raise OSError("synthetic failure entering Live cleanup")


def test_a_joining_stop_failing_in_cleanup_leaves_the_first_its_notice(monkeypatch):
    """A second stop of A raises in Live cleanup while the first still waits
    for A's job. The first still closes A and sends Paused and the stopped
    update, and the turn stays held until then. (A stop can fail only before
    it waits, so the first stop of a run fails only when it is alone.)"""

    async def go():
        w = World(monkeypatch)
        await w.a_running()
        s = w.session
        s.ws = object()
        s.emit.reset_mock()
        first = asyncio.create_task(s.stop())
        await asyncio.sleep(0)
        assert s.stopping and not first.done()
        s.live = FailingLive()
        with pytest.raises(OSError, match="synthetic"):
            await s.call("stop")
        s.live = None
        assert s.stopping and not first.done() and s.turn_busy()
        with pytest.raises(ValueError, match=BUSY):
            await s.start("B")
        w.let_go.set()
        await first
        assert w.states() == [("A", "done", True)] and s.current is None
        assert sorted(terminal(s.emit)) == ["Paused", "stopped"]
        await next_request_runs(w, "B")

    run(go())


def test_control_a_lone_stop_failing_in_cleanup_still_opens_the_turn(monkeypatch):
    async def go():
        w = World(monkeypatch)
        s = w.session
        s.live = FailingLive()
        with pytest.raises(OSError, match="synthetic"):
            await s.stop()
        assert not s.stopping
        s.live = None
        await next_request_runs(w, "A")

    run(go())
