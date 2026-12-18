"""`freefall run` keeps its tasks in tasks.sqlite, which outlives the process,
and every later run lists each task that is not done in its planner's prompt.
A request the user stopped (Esc twice, Ctrl+C), or one that never started, is
closed, so the next run is not told it is pending work. A run out of turns, or
one that failed after it acted, stays available to `task activate`. That
includes a stop the app made itself: a line denied or failed, or the screen
capture lost."""

import asyncio
from contextlib import closing

import pytest

from freefall import cli, safety
from freefall.providers.fake import FakeProvider
from freefall.tasks import TaskStore
from test_voice_local import _fake_capture

A = "archive the March invoices"
B = "rename the report to final"


class ModelDown(Exception):
    """A model call that fails before any reply (no status, so not a blip)."""


class Planner(FakeProvider):
    """Scripted planner; `before(n)` runs before call n (0-based), and a
    ModelDown in the script fails that call."""

    def __init__(self, script, before=None):
        super().__init__(script=["" if isinstance(s, Exception) else s for s in script])
        self.failures = {i: s for i, s in enumerate(script) if isinstance(s, Exception)}
        self.before = before

    async def stream(self, *args, **kwargs):
        n = len(self.calls)
        if self.before:
            self.before(n)
        if n in self.failures:
            self.calls.append({"messages": kwargs.get("messages") or args[0], "images": 0})
            raise self.failures[n]
        async for chunk in super().stream(*args, **kwargs):
            yield chunk


def run(monkeypatch, tmp_path, title, script, *, before=None, max_turns=3):
    _fake_capture(monkeypatch)
    planner = Planner(script, before)
    monkeypatch.setattr("freefall.providers.get_provider", lambda *_: planner)
    cfg = cli.Config(
        provider="fake:scripted",
        decider="fake",
        data_dir=str(tmp_path),
        runs_dir=str(tmp_path / "runs"),
        max_turns=max_turns,
    )
    monkeypatch.setattr(cli, "load_config", lambda *_: cfg)
    code = cli.main(["run", "--text", title, "--no-tap"])
    return code, [call["messages"][-1].content for call in planner.calls]


def listed(prompt, title):
    return [line for line in prompt.splitlines() if line.startswith("#") and line.endswith(f"] {title}")]


def statuses(tmp_path):
    with closing(TaskStore(tmp_path / "tasks.sqlite")) as store:
        return [(t.title, t.status) for t in store.list()]


@pytest.fixture
def switches(monkeypatch):
    made = []

    class Recorded(safety.KillSwitch):
        def __init__(self, *a, **k):
            super().__init__(*a, **k)
            made.append(self)

    monkeypatch.setattr(safety, "KillSwitch", Recorded)
    return made


def esc_twice(switch):
    switch.on_escape(100.0)
    switch.on_escape(100.2)


def test_a_request_stopped_with_esc_twice_is_not_pending_work_for_the_next_one(monkeypatch, tmp_path, switches):
    def stop_on_turn_two(n):
        if n == 1:
            esc_twice(switches[-1])

    code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", "click 20 20\n", 'done "x"\n'], before=stop_on_turn_two)
    assert code == 1 and switches[-1].reason == "Esc pressed twice"
    assert statuses(tmp_path) == [(A, "done")]
    code, prompts = run(monkeypatch, tmp_path, B, ['done "renamed"\n'])
    assert code == 0
    assert listed(prompts[0], A) == [] and listed(prompts[0], B) == [f"#2 [active] {B}"]


def test_a_request_that_never_saw_the_screen_is_listed_once_on_retry(monkeypatch, tmp_path):
    async def no_frame(self, timeout=5.0):
        return None

    with monkeypatch.context() as m:
        m.setattr("freefall.capture.ring.FrameRing.wait_first", no_frame)
        code, prompts = run(monkeypatch, tmp_path, A, ['done "x"\n'])
    assert code == 1 and prompts == []
    assert statuses(tmp_path) == [(A, "done")]
    code, prompts = run(monkeypatch, tmp_path, A, ['done "archived"\n'])
    assert code == 0 and listed(prompts[0], A) == [f"#2 [active] {A}"]
    assert statuses(tmp_path) == [(A, "done"), (A, "done")]


def test_a_request_whose_first_model_call_failed_is_listed_once_on_retry(monkeypatch, tmp_path):
    code, prompts = run(monkeypatch, tmp_path, A, [ModelDown("401 unauthorized (synthetic)")])
    assert code == 1 and len(prompts) == 1
    assert statuses(tmp_path) == [(A, "done")]
    code, prompts = run(monkeypatch, tmp_path, A, ['done "archived"\n'])
    assert code == 0 and listed(prompts[0], A) == [f"#2 [active] {A}"]


def test_ctrl_c_closes_the_request(monkeypatch, tmp_path):
    from freefall.brain import Brain

    async def interrupted(self, task):
        raise KeyboardInterrupt

    with monkeypatch.context() as m:
        m.setattr(Brain, "run", interrupted)
        code, _ = run(monkeypatch, tmp_path, A, ['done "x"\n'])
    assert code == 130
    assert statuses(tmp_path) == [(A, "done")]


def test_a_cancelled_run_closes_the_request(monkeypatch, tmp_path):
    """Ctrl+C under asyncio.run reaches the coroutine as a cancel."""
    from freefall.brain import Brain

    async def cancelled(self, task):
        raise asyncio.CancelledError

    with monkeypatch.context() as m:
        m.setattr(Brain, "run", cancelled)
        with pytest.raises(asyncio.CancelledError):
            run(monkeypatch, tmp_path, A, ['done "x"\n'])
    assert statuses(tmp_path) == [(A, "done")]


def test_control_a_finished_request_is_closed(monkeypatch, tmp_path):
    code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", 'done "archived"\n'])
    assert code == 0 and statuses(tmp_path) == [(A, "done")]


def test_control_a_run_out_of_turns_stays_available(monkeypatch, tmp_path):
    code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n"], max_turns=1)
    assert code == 0 and statuses(tmp_path) == [(A, "active")]
    code, prompts = run(monkeypatch, tmp_path, B, ['done "renamed"\n'])
    assert listed(prompts[0], A) == [f"#1 [queued] {A}"]


def test_control_a_model_failure_after_a_command_stays_available(monkeypatch, tmp_path):
    code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", ModelDown("401 unauthorized (synthetic)")])
    assert code == 1 and statuses(tmp_path) == [(A, "active")]
    code, prompts = run(monkeypatch, tmp_path, B, ["task activate 1\n", 'done "archived"\n'])
    assert code == 0 and listed(prompts[0], A) == [f"#1 [queued] {A}"]
    assert listed(prompts[1], A) == [f"#1 [active] {A}"]


def test_control_a_model_failure_after_a_planner_reply_stays_available(monkeypatch, tmp_path):
    """Turn 1 answered (a note, no command); turn 2's call failed: the run had started."""
    code, _ = run(monkeypatch, tmp_path, A, ['note "invoices are in Finance"\n', ModelDown("401 (synthetic)")])
    assert code == 1 and statuses(tmp_path) == [(A, "active")]


def test_control_a_stop_leaves_a_task_the_planner_activated_alone(monkeypatch, tmp_path, switches):
    """Only this command's own request is closed."""
    with closing(TaskStore(tmp_path / "tasks.sqlite")) as store:
        store.add("earlier job")

    def stop_on_turn_two(n):
        if n == 1:
            esc_twice(switches[-1])

    code, _ = run(monkeypatch, tmp_path, A, ["task activate 1\n", "click 10 10\n"], before=stop_on_turn_two)
    assert code == 1
    assert statuses(tmp_path) == [("earlier job", "active"), (A, "done")]


def fail_line(monkeypatch, which, error):
    """Executor call `which` (1-based) reports an error, as when the target is gone."""
    from freefall.act import executor

    real, seen = executor.Executor.execute, []

    async def execute(self, cmd, frame):
        seen.append(cmd.raw)
        if len(seen) == which:
            return executor.ExecResult(cmd, error=error)
        return await real(self, cmd, frame)

    monkeypatch.setattr(executor.Executor, "execute", execute)


def deny_line(monkeypatch, which):
    """The gate's final verdict `which` (1-based) is a deny."""
    from freefall.brain import Brain
    from freefall.safety.gate import Verdict

    real, seen = Brain._finalize, []

    async def finalize(self, cmd, assessed):
        seen.append(cmd.raw)
        if len(seen) == which:
            return Verdict("deny", "synthetic policy")
        return await real(self, cmd, assessed)

    monkeypatch.setattr(Brain, "_finalize", finalize)


def still_offered(monkeypatch, tmp_path):
    assert statuses(tmp_path) == [(A, "active")]
    code, prompts = run(monkeypatch, tmp_path, B, ['done "renamed"\n'])
    assert code == 0 and listed(prompts[0], A) == [f"#1 [queued] {A}"]


def test_control_a_line_that_failed_after_a_click_stays_available(monkeypatch, tmp_path, switches):
    with monkeypatch.context() as m:
        fail_line(m, 2, "synthetic: the window closed")
        code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", "click 20 20\n", 'done "x"\n'])
    assert code == 1 and switches[-1].reason.startswith("click failed")
    still_offered(monkeypatch, tmp_path)


def test_control_a_line_the_gate_denied_after_a_click_stays_available(monkeypatch, tmp_path, switches):
    with monkeypatch.context() as m:
        deny_line(m, 2)
        code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", "click 20 20\n", 'done "x"\n'])
    assert code == 1 and switches[-1].reason == "click denied"
    still_offered(monkeypatch, tmp_path)


def test_control_lost_screen_capture_after_a_click_stays_available(monkeypatch, tmp_path, switches):
    def lose_capture(n):
        if n == 1:
            switches[-1].trigger("screen capture failed")  # what the CLI's capture_lost fires

    code, _ = run(monkeypatch, tmp_path, A, ["click 10 10\n", "click 20 20\n"], before=lose_capture)
    assert code == 1 and switches[-1].reason == "screen capture failed"
    still_offered(monkeypatch, tmp_path)
