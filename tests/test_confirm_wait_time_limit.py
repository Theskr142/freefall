"""A task's time limit (max_seconds) is for the task's own work, not for the
time the user takes to answer a confirmation.

The app's brain wraps each task in a session timeout and the planner loop
checks the elapsed time before each turn. A line that needs the user's Yes
waits up to 60 seconds for it, and both limits used to count that wait: with
the default 120 seconds, two slow answers ended the task as "Task exceeded its
time limit", dropped the line being asked about and, with a planner on this
computer, said the model was too slow. The CLI (`freefall run --live`) also
enforces its deadline during each turn.

Times are scaled: a 1.5 second limit and 1.0 second answers stand for 120
seconds and answers inside the 60 second countdown. No real input, model,
network or app: a stand-in planner, a test socket client and the recording
input backend.
"""

import asyncio
import json
import time

from brain_host import as_brain_host
from freefall.decide.fake import FakeDecider
from freefall.safety import gate as safety_gate
from freefall.safety.gate import terminal_confirm
from test_background_recovery import planner
from test_brain import make
from test_server import DELETE, ack, client, send

LIMIT = 1.5
SLOW = 1.0  # one such answer fits in the limit, two do not
ASKS = [[DELETE], [DELETE], ['done "deleted"']]  # each line asks; one per turn, so the turn check runs too


def app_run(monkeypatch, waits, turns=ASKS, ack_lines=True, response_s=0.05, approve=True, session=None):
    """The app's brain over real WebSocket frames, in Background mode. The
    client answers confirmation i with Yes (or `approve`) after waits[i]
    seconds and acknowledges each command unless `ack_lines` is False. No
    frame follows a line, so the brain waits `response_s` for the screen to
    react. `session`, if given, is called with the server's session first."""
    as_brain_host(monkeypatch, "macos")
    seen = []
    planner(monkeypatch, turns, seen)

    async def run():
        async with client("background", platform="macos") as (ws, s):
            s.cfg.provider = "openrouter:test/planner"
            s.cfg.max_seconds = LIMIT
            s.cfg.app_response_timeout_s = response_s
            if session is not None:
                session(s)
            await send(ws, "input.text.append", text="delete the two files")
            asked, sent, errors = 0, [], []
            async with asyncio.timeout(20):
                while True:
                    msg = json.loads(await ws.recv())
                    kind, data = msg["type"], msg["data"]
                    if kind == "confirm.request":
                        await asyncio.sleep(waits[asked] if asked < len(waits) else 0)
                        asked += 1
                        await send(ws, "confirm.reply", confirm_id=data["confirm_id"], approved=approve)
                    elif kind == "computer.commands":
                        for c in data["cmds"]:
                            sent.append(c["line"])
                            if ack_lines:
                                await ack(ws, c)
                    elif kind == "error":
                        errors.append(data["code"])
                    elif kind == "task.updated" and data.get("state") in ("done", "stopped"):
                        return data["state"], sent, errors, asked

    return asyncio.run(run())


def test_two_slow_answers_do_not_end_the_task(monkeypatch):
    state, sent, errors, asked = app_run(monkeypatch, (SLOW, SLOW))
    assert asked == 2 and errors == []
    assert state == "done" and sent == [DELETE, DELETE, 'done "deleted"']


def test_an_answer_longer_than_the_limit_is_not_cut_off(monkeypatch):
    """Neither limit runs while a prompt is open: an answer after more than
    the whole limit is still honoured, and the line it was for runs."""
    state, sent, errors, asked = app_run(monkeypatch, (LIMIT + 0.5,), turns=[[DELETE], ['done "deleted"']])
    assert (state, sent, errors, asked) == ("done", [DELETE, 'done "deleted"'], [], 1)


def test_control_both_answered_at_once(monkeypatch):
    state, sent, errors, _ = app_run(monkeypatch, (0, 0))
    assert (state, sent, errors) == ("done", [DELETE, DELETE, 'done "deleted"'], [])


def test_control_one_slow_answer_fits(monkeypatch):
    state, sent, errors, _ = app_run(monkeypatch, (SLOW, 0))
    assert (state, sent, errors) == ("done", [DELETE, DELETE, 'done "deleted"'], [])


def test_control_the_tasks_own_time_still_counts(monkeypatch):
    """No prompt: the client never acknowledges a click, so the task waits
    on its own and still ends at the limit."""
    t0 = time.perf_counter()
    turns = [["click 10 10"], ['done "late"']]
    # The brain would wait 30 s for the client; the task limit comes first.
    state, sent, errors, asked = app_run(monkeypatch, (), turns=turns, ack_lines=False, response_s=30.0)
    took = time.perf_counter() - t0
    assert (state, sent, errors, asked) == ("stopped", ["click 10 10"], ["timeout"], 0)
    assert LIMIT - 0.2 <= took < LIMIT + 5


# Only the wait for the answer is the user's. The writes around it (the
# "Waiting for you" label, the request itself, the "Working" label after the
# answer) are the task's own: one that hangs still ends the task at its limit.
ONE = [[DELETE], ['done "deleted"']]
STUCK = LIMIT + 0.5


def slow_write(which):
    """Makes one of the three writes around the first prompt take STUCK
    seconds: "waiting" (the label before), "request" (the request frame) or
    "working" (the label after the answer)."""

    def patch(s):
        label, emit = s.label, s.emit
        state = {"asked": False, "slowed": False}

        async def stall():
            if not state["slowed"]:
                state["slowed"] = True
                await asyncio.sleep(STUCK)

        async def slow_label(value):
            if (which == "waiting" and value == "Waiting for you") or (
                which == "working" and value == "Working" and state["asked"]
            ):
                await stall()
            return await label(value)

        async def slow_emit(kind, **data):
            if kind == "confirm.request":
                if which == "request":
                    await stall()
                state["asked"] = True
            return await emit(kind, **data)

        s.label, s.emit = slow_label, slow_emit

    return patch


def test_a_stuck_waiting_label_counts_toward_the_limit(monkeypatch):
    state, sent, errors, asked = app_run(monkeypatch, (0,), turns=ONE, session=slow_write("waiting"))
    assert (state, sent, errors, asked) == ("stopped", [], ["timeout"], 0)


def test_a_stuck_request_write_counts_toward_the_limit(monkeypatch):
    state, sent, errors, asked = app_run(monkeypatch, (0,), turns=ONE, session=slow_write("request"))
    assert (state, sent, errors, asked) == ("stopped", [], ["timeout"], 0)


def test_a_stuck_working_label_after_the_answer_counts_toward_the_limit(monkeypatch):
    state, sent, errors, asked = app_run(monkeypatch, (0,), turns=ONE, session=slow_write("working"))
    assert (state, sent, errors, asked) == ("stopped", [], ["timeout"], 1)


def test_control_a_slow_no_is_the_users_time_too(monkeypatch):
    """A No after more than the whole limit ends the task the way a quick No
    does (the user stopped it), not as a timeout."""
    slow = app_run(monkeypatch, (STUCK,), turns=ONE, approve=False)
    quick = app_run(monkeypatch, (0,), turns=ONE, approve=False)
    assert slow == quick == ("stopped", [], ["stopped"], 1)


# ------------------------------------------------------------- command line
def cli_run(monkeypatch, waits, script=('type "one"\n', 'type "two"\n', 'done "typed"\n')):
    """The command line's planner loop (`freefall run --live`) with its real
    terminal prompt: terminal_confirm, whose keyboard read answers "y" after
    waits[i] seconds. The recording input backend posts nothing for real."""
    asked = []

    def answer(prompt):  # terminal_confirm runs it in a worker thread
        time.sleep(waits[len(asked)] if len(asked) < len(waits) else 0)
        asked.append(prompt)
        return "y"

    monkeypatch.setattr(safety_gate, "ask_line", answer)
    brain, provider, backend, _ = make(
        list(script),
        decider=FakeDecider({"risk": 4}),  # every typing line asks
        dry_run=False,
        max_turns=5,
        max_seconds=LIMIT,
        verify_done=False,
        app_response_timeout_s=0.01,
    )
    brain.gate.live = True
    brain.gate.confirm = terminal_confirm
    result = asyncio.run(brain.run("type two words"))
    typed = [t.command for t in result.timings if t.command.startswith("type")]
    return result.status, typed, len(asked), len(provider.calls)


def test_cli_two_slow_answers_do_not_end_the_run(monkeypatch):
    assert cli_run(monkeypatch, (SLOW, SLOW)) == ("done", ['type "one"', 'type "two"'], 2, 3)


def test_cli_control_both_answered_at_once(monkeypatch):
    assert cli_run(monkeypatch, (0, 0)) == ("done", ['type "one"', 'type "two"'], 2, 3)


def test_cli_control_its_own_time_still_counts(monkeypatch):
    """Fast answers, but a planner that takes most of the limit per reply:
    the run's own time passes the limit and it ends as a timeout."""
    import freefall.providers.fake as fake

    real = fake.FakeProvider.stream
    started = 0

    async def slow(self, *a, **kw):
        nonlocal started
        started += 1
        await asyncio.sleep(0.9)
        async for chunk in real(self, *a, **kw):
            yield chunk

    monkeypatch.setattr(fake.FakeProvider, "stream", slow)
    status, typed, asked, calls = cli_run(monkeypatch, (0, 0))
    # The deadline interrupts the second reply before it can ask for input.
    assert status == "timeout" and started == 2
    assert calls == asked == 1 and typed == ['type "one"']


# ------------------------------------------------------------- the measure
def test_the_measure_counts_nested_prompts_once_and_holds_a_limit_meanwhile():
    """A terminal prompt inside the gate's counts once; a limit does not run
    while a prompt is open and then runs out with the time it had left."""
    from freefall.safety.gate import UserWait

    seen = {}

    async def go():
        wait = UserWait()
        loop = asyncio.get_running_loop()
        async with wait.limit(0.3) as limit:
            with wait.waiting():
                with wait.waiting():
                    await asyncio.sleep(0.4)  # past the whole limit
            seen.update(held=not limit.expired(), total=wait.total, resumed=loop.time())
            try:
                await asyncio.sleep(2)
            finally:
                seen["fired"] = loop.time() - seen["resumed"]

    try:
        asyncio.run(go())
    except TimeoutError:
        seen["timeout"] = True
    assert seen["held"] and seen.get("timeout")
    assert 0.35 <= seen["total"] < 0.8
    assert 0.2 <= seen["fired"] < 0.8  # the 0.3 s it had left, not 0 and not a fresh limit
