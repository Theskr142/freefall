"""User takeover can arrive while a streamed command is being assessed."""

import asyncio

import pytest

from freefall.decide.fake import FakeDecider
from freefall.types import Frame

from brain_host import as_brain_host
from test_brain import make


@pytest.mark.parametrize(("action", "risk"), [("click 1 1", 0), ('type "sample"', 4)])
def test_takeover_discards_the_pending_action_and_replans(action, risk):
    async def run():
        checking, resume = asyncio.Event(), asyncio.Event()
        prompts = []

        class Delayed(FakeDecider):
            async def decide(self, questions, **kwargs):
                if questions[0].name == "risk":
                    checking.set()
                    await resume.wait()
                return await super().decide(questions, **kwargs)

        async def confirm(cmd, verdict):
            prompts.append(cmd.verb)
            return True

        scripts = [f'{action}\npress tab\ndone "old"\n', 'done "fresh"\n']
        brain, provider, backend, _ = make(
            scripts, decider=Delayed({"risk": risk, "step_done": 0.99}), dry_run=False, app_response_timeout_s=0.01
        )
        brain.gate.live = True
        brain.gate.confirm = confirm
        provider.chunk = 1000  # all lines queued together
        job = asyncio.create_task(brain.run("fill the field"))
        await asyncio.wait_for(checking.wait(), 1)
        brain.interrupt("user mouse_down")
        frame = brain.ring.newest()
        brain.ring.push(Frame(b"new", frame.width, frame.height, brain.clock.now(), display=frame.display))
        resume.set()
        result = await asyncio.wait_for(job, 2)
        assert prompts == [] and backend.posted == []
        assert result.status == "done" and result.summary == "fresh"
        assert [t.command for t in result.timings] == ['done "fresh"']
        context = provider.calls[1]["messages"][1].content
        assert "skipped: interrupted" in context and "user interrupted" in context

    asyncio.run(run())


@pytest.mark.parametrize(
    ("when", "expected"),
    [
        ("focus", ["focus"]),
        ("recheck", ["focus", "recheck"]),
        ("confirm", ["focus", "recheck", "confirm"]),
    ],
)
@pytest.mark.parametrize("stop", [False, True])
def test_interruption_during_field_retry_discards_the_original_line(monkeypatch, when, expected, stop):
    from freefall.act.executor import ExecResult
    from freefall.elements import ElementStore

    from test_elements import FIELD, table

    as_brain_host(monkeypatch, "macos")
    brain, _, _, decider = make(
        ['type #1 "sample"\n', 'done "fresh"\n'], platform="macos", app_client=True, dry_run=False
    )
    brain.elements = ElementStore()
    brain.elements.put(table(FIELD, seq=brain.ring.newest().seq, size=(1280, 831)))
    decider.answers["risk"] = 4
    assess = brain.gate.assess
    calls = []

    def stage(name):
        calls.append(name)
        if when == name:
            if stop:
                brain.killswitch.trigger("stopped")
            else:
                brain.interrupt("user input")
            frame = brain.ring.newest()
            brain.ring.push(Frame(b"new", frame.width, frame.height, brain.clock.now(), display=frame.display))

    async def execute(cmd, frame):
        if cmd.args.get("ax_only"):
            stage("focus")
            return ExecResult(cmd, error="ax_focus_failed")
        if cmd.verb == "el_type":
            calls.append("type")
        return ExecResult(cmd)

    async def check(*args, **kwargs):
        verdict = await assess(*args, **kwargs)
        if not kwargs.get("allow_fast", True):
            stage("recheck")
        return verdict

    async def confirm(cmd, verdict):
        stage("confirm")
        return True

    brain.executor.execute = execute
    brain.gate.assess = check
    brain.gate.live = True
    brain.gate.confirm = confirm
    result = asyncio.run(brain.run("fill the search field"))
    assert calls == expected
    if stop:
        assert result.status == "stopped" and not result.timings
    else:
        assert result.status == "done" and result.summary == "fresh"
        assert [t.command for t in result.timings] == ['done "fresh"']


@pytest.mark.parametrize("stop", [False, True])
def test_typing_yes_at_the_prompt_confirms_unless_the_user_also_stopped(stop):
    brain, _, backend, _ = make(
        'type "sample"\n', decider=FakeDecider({"risk": 4}), dry_run=False, max_turns=1, app_response_timeout_s=0.01
    )

    async def confirm(cmd, verdict):
        # The terminal monitor observes the user's own confirmation keystrokes.
        brain.interrupt("user key_down")
        if stop:
            brain.killswitch.trigger("stopped")
        return True

    brain.gate.live = True
    brain.gate.confirm = confirm
    result = asyncio.run(brain.run("fill the field"))
    if stop:
        assert result.status == "stopped" and not result.timings and not backend.posted
    else:
        assert [e.text for e in backend.posted] == ["sample"]


@pytest.mark.parametrize("when", ["before", "started", "assessment", "finished", "finished hold"])
def test_interrupted_client_batch_stops_without_acting(when):
    from freefall.config import Config
    from freefall.server.session import Session

    async def run():
        session = Session(Config(provider="fake", decider="fake"))
        session.ring.push(Frame(b"test", 80, 60, 0))
        events = []

        async def emit(kind, **fields):
            events.append((kind, fields))
            if kind == "computer.safety.started" and when == "started":
                brain.interrupt("user input")
            if kind == "computer.safety.finished" and when.startswith("finished"):
                brain.interrupt("needs_replan")

        session.emit = emit
        brain = session.brain()
        assess = brain.gate.assess

        async def interrupted(*args, **kwargs):
            verdict = await assess(*args, **kwargs)
            brain.interrupt("needs_replan")
            return verdict

        if when == "before":
            brain.killswitch.trigger("stopped")
        elif when == "assessment":
            brain.gate.assess = interrupted
        await brain.raw(["hold shift" if when == "finished hold" else "click 1 1", "press tab"])
        assert brain.executor.backend.posted == [] and brain.timings == []
        assert not session.held
        if when == "before":
            assert events == []
            return
        assert not brain.killswitch.stopped
        assert [kind for kind, _ in events] == ["computer.safety.started", "computer.safety.finished"]
        started, finished = (data for _, data in events)
        assert finished["cmd_id"] == started["cmd_id"]
        if not when.startswith("finished"):
            assert finished["outcome"] == "block"

    asyncio.run(run())


def test_interrupt_still_allows_the_move_back_before_releasing_the_mouse():
    brain, provider, backend, _ = make(["move 10 10\nhold mouse\nmove 80 50\n", 'done "checked"\n'])
    execute = brain.executor.execute

    async def take_over(cmd, frame):
        result = await execute(cmd, frame)
        if cmd.raw == "move 80 50":
            brain.interrupt("user input")
        return result

    brain.executor.execute = take_over
    result = asyncio.run(brain.run("select"))
    assert result.summary == "checked"
    assert "user interrupted" in provider.calls[1]["messages"][1].content
    assert [e.kind for e in backend.posted] == ["mouse_move", "mouse_down", "mouse_drag", "mouse_drag", "mouse_up"]
    start, back = backend.posted[0], backend.posted[-2]
    assert (back.x, back.y) == (start.x, start.y)


def test_interrupted_attempts_do_not_count_as_repeated_clicks():
    brain, _, backend, _ = make(["click 1 1\n"] * 3, dry_run=False, app_response_timeout_s=0.01)
    assess = brain.gate.assess
    attempts = 0

    async def interrupt_twice(*args, **kwargs):
        nonlocal attempts
        verdict = await assess(*args, **kwargs)
        attempts += 1
        if attempts <= 2:
            brain.interrupt("user input")
        return verdict

    brain.gate.assess = interrupt_twice
    result = asyncio.run(brain.run("click the field"))
    assert [t.turn for t in result.timings] == [3]
    assert [e.kind for e in backend.posted].count("mouse_down") == 1


def test_a_line_that_ran_keeps_its_timing_when_a_later_batch_line_is_skipped():
    # A takeover while the second line of a client batch waited for the gate
    # discards that line (no timing, its check closed as blocked) and keeps
    # the timing of the first line, which did run.
    from freefall.config import Config
    from freefall.server.session import Session

    async def run():
        session = Session(Config(provider="fake", decider="fake"))
        session.ring.push(Frame(b"test", 80, 60, 0))
        events = []

        async def emit(kind, **fields):
            events.append((kind, fields))

        session.emit = emit
        brain = session.brain()
        assess = brain.gate.assess

        async def interrupted(cmd, *args, **kwargs):
            verdict = await assess(cmd, *args, **kwargs)
            if cmd.verb == "click":
                brain.interrupt("user input")
            return verdict

        brain.gate.assess = interrupted
        await brain.raw(["move 10 10", "click 20 20"])
        assert [t.command for t in brain.timings] == ["move 10 10"]
        assert [e.kind for e in brain.executor.backend.posted] == ["mouse_move"]
        kinds = [kind for kind, _ in events]
        assert kinds.count("computer.safety.started") == 2
        assert kinds.count("computer.safety.finished") == 2
        assert kinds.count("clock.report") == 1  # only the line that ran
        assert events[-1][1]["outcome"] == "block"

    asyncio.run(run())


@pytest.mark.parametrize("verify_done", [False, True])
def test_takeover_during_done_check_replans(verify_done):
    async def run():
        brain, provider, backend, _ = make(['done "old"\n', 'done "fresh"\n'], verify_done=verify_done)
        finalize = brain.gate.finalize

        async def interrupted(cmd, verdict):
            result = await finalize(cmd, verdict)
            if cmd.verb == "done" and cmd.args["text"] == "old":
                brain.interrupt("user mouse_down")
                frame = brain.ring.newest()
                brain.ring.push(Frame(b"new", frame.width, frame.height, brain.clock.now(), display=frame.display))
            return result

        brain.gate.finalize = interrupted
        result = await asyncio.wait_for(brain.run("check the result"), 2)
        assert (result.status, result.summary) == ("done", "fresh")
        assert len(provider.calls) == 2 and not backend.posted
        assert [t.command for t in result.timings] == ['done "fresh"']

    asyncio.run(run())


@pytest.mark.parametrize("phase", ["started", "finished"])
@pytest.mark.parametrize("drawing", ["@existing keep", "@new keep", "keep"])
def test_interrupted_drawing_returns_only_its_own_slot(phase, drawing):
    from freefall.config import Config
    from freefall.server.session import Session

    async def run():
        session = Session(Config(provider="fake", decider="fake"))
        session.ring.push(Frame(b"test", 80, 60, 0))
        brain = session.brain()
        brain.cfg.draw = True
        brain.draw_budget.kept.add("existing")
        brain.draw_budget.kept_anonymous = 1

        async def emit(kind, **fields):
            if kind == "computer.safety." + phase:
                brain.interrupt("user input")

        session.emit = emit
        try:
            await brain.raw([f"box 1 1 5 5 {drawing}"])
            assert brain.draw_budget.kept == {"existing"}
            assert brain.draw_budget.kept_anonymous == 1
            assert not brain.timings
        finally:
            await session.close()

    asyncio.run(run())


def test_queued_client_line_after_takeover_cannot_trigger_early_done():
    from freefall.config import Config
    from freefall.server.session import Session

    from test_brain import DryRunBackend, FakeProvider

    async def run():
        session = Session(Config(provider="fake", decider="fake"))
        session.ring.push(Frame(b"old", 80, 60, 0))
        model = FakeProvider(script=['wait 1\npress tab\ndone "old"\n', 'done "fresh"\n'], chunk=1000)
        brain = session.brain(model=model)
        assert session.local and type(brain.executor.backend) is DryRunBackend
        brain.cfg.dry_run = False  # enable the early completion judge, keeping the fake sink
        brain.cfg.app_response_timeout_s = 0.01
        brain.decider = FakeDecider({"risk": 0, "step_done": 0.99})
        dispatch = brain._dispatch

        async def interrupt_between_lines(cmd, *args, **kwargs):
            await dispatch(cmd, *args, **kwargs)
            if cmd.verb == "wait":
                brain.interrupt("user input")
                session.ring.push(Frame(b"new", 80, 60, brain.clock.now()))

        brain._dispatch = interrupt_between_lines
        try:
            result = await asyncio.wait_for(brain.run("check the result"), 2)
            assert not brain.executor.backend.posted
            assert (result.status, result.summary) == ("done", "fresh")
        finally:
            await session.close()

    asyncio.run(run())
