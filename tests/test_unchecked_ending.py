"""A task that worked, on a computer without an OpenAI key.

The brain's checker is an OpenAI model. Without that key it falls back to the
offline checker, which cannot look at pictures and answers 0.5 to every
question about one. That is no proof that a task is done, and no sign that it
failed: the person gets the model's words, and after a task that did something
is told that nothing could check it. A plain answer stays plain. Offline: a real brain session, a scripted planner, no window, no input.
"""

import asyncio
import json
import re
from contextlib import closing

import pytest

from brain_host import as_brain_host
from freefall.brain import Brain
from freefall.cli import serve_notes
from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.providers.fake import FakeProvider
from freefall.tasks import TaskStore
from test_brain import _clicks, _live
from test_cli_task_history import run_request
from test_server import ack, client, send

ANSWER = 'done "The shirt costs 42 euros."\n'


REMARK = " (I couldn't check this on the screen.)"


def ask(monkeypatch, decider, *replies, answers=None):
    as_brain_host(monkeypatch, "windows")
    monkeypatch.setenv("FREEFALL_FAKE_ANSWERS", json.dumps(answers or {}))
    monkeypatch.setenv("OPENROUTER_API_KEY", "test-key")
    asked = []

    class Planner(FakeProvider):
        async def stream(self, messages, *a, **kw):
            asked.append("\n".join(str(m.content) for m in messages))
            yield replies[min(len(asked), len(replies)) - 1]

    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: Planner())

    async def go():
        async with client("background", platform="windows", target_app="Shop") as (ws, s):
            s.cfg.provider, s.cfg.decider = "openrouter:test/planner", decider
            s.memory = "- likes tea"  # past tasks go into the next request
            await send(ws, "input.text.append", text="how much is the shirt")
            errors = []
            async with asyncio.timeout(10):
                while True:
                    event = json.loads(await ws.recv())
                    data = event["data"]
                    if event["type"] == "error":
                        errors.append(data["code"])
                    if event["type"] == "computer.commands":
                        for c in data["cmds"]:
                            await ack(ws, c)
                    if event["type"] == "task.updated" and data["state"] in ("done", "stopped"):
                        [t] = [t for t in s.tasks.list() if t.id == data["task_id"]]
                        past = [str(h) for h in s._history]
                        return data["state"], data["notes"][-1], errors, s.describe_mcp(t)["outcome"], past, asked

    return asyncio.run(go())


def test_without_an_openai_key_the_person_still_gets_the_answer(monkeypatch):
    for name in ("OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "TYPESAFE_API_KEY"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("OPENROUTER_API_KEY", "test-key")
    cfg = Config()
    serve_notes(cfg)  # what the brain picks at its start
    assert cfg.decider == "local"
    state, note, errors, outcome, past, asked = ask(monkeypatch, cfg.decider, ANSWER)
    assert (state, errors) == ("done", [])
    assert note == "The shirt costs 42 euros.", "a plain answer stays plain"
    assert outcome == "unverified", "never counted as completed"
    assert len(asked) == 1 and "not finished" not in past[-1]


@pytest.mark.parametrize(
    ("line", "remark"), [("click 10 10", REMARK), ('open "Shop"', REMARK), ("press tab", REMARK), ("scroll 0 -300", "")]
)
def test_the_remark_comes_only_when_the_task_did_something(monkeypatch, line, remark):
    state, note, errors, outcome, past, _ = ask(monkeypatch, "local", line + "\n", ANSWER)
    assert (state, errors, outcome) == ("done", [], "unverified")
    assert note == "The shirt costs 42 euros." + remark and ("couldn't check" in past[-1]) == bool(remark)


def test_done_alone_says_so_too(monkeypatch):
    state, note, errors, outcome, *_ = ask(monkeypatch, "local", "press tab\n", "done\n")
    assert (state, errors, outcome) == ("done", [], "unverified")
    assert note == "Finished, but I couldn't check it on the screen."
    assert ask(monkeypatch, "local", "done\n")[1] == "done"


def test_a_check_that_fails_is_the_same(monkeypatch):
    async def no_verdict(self, summary):
        return None

    monkeypatch.setattr("freefall.brain.loop.Brain._verify_done", no_verdict)
    state, note, errors, outcome, *_ = ask(monkeypatch, "fake", "press tab\n", ANSWER)
    assert (state, errors, outcome) == ("done", [], "unverified") and note.endswith(REMARK)


@pytest.mark.parametrize(
    ("p", "end"), [(1.0, ("done", [], "completed")), (0.0, ("stopped", ["unverified"], "stopped"))]
)
def test_control_a_checker_that_can_see_decides(monkeypatch, p, end):
    state, note, errors, outcome, *_ = ask(monkeypatch, "fake", ANSWER, answers={"step_done": p})
    assert (state, errors, outcome) == end and "couldn't check" not in note


@pytest.mark.parametrize("p", [0.5, 0.51])
def test_even_odds_are_no_proof_and_nothing_runs_twice(p):
    brain, _, backend, _ = _live(["click 1 1\n", 'done "opened"\n'], decider=FakeDecider({"risk": 0, "step_done": p}))
    result = asyncio.run(brain.run("open it"))
    assert (result.status, result.unchecked) == (("unverified", True) if p == 0.5 else ("done", False))
    assert _clicks(backend) == 1


@pytest.mark.parametrize("unchecked, left", [(True, []), (False, ["[queued] email the report"])])
def test_the_next_command_does_not_read_it_as_work_to_do(monkeypatch, tmp_path, unchecked, left):
    """`freefall run` keeps its tasks on disk. The control is a run the checker did not accept: it stays open."""
    run = Brain.run

    async def ends_unverified(self, task):
        result = await run(self, task)
        result.status, result.unchecked = "unverified", unchecked
        return result

    with monkeypatch.context() as first:
        first.setattr(Brain, "run", ends_unverified)
        run_request(first, tmp_path, "email the report", 'done "sent"\n')
    prompts = run_request(monkeypatch, tmp_path, "open the calculator", 'done "ok"\n')
    assert re.findall(r"\[queued\] .*", prompts[0]) == left
    with closing(TaskStore(tmp_path / "tasks.sqlite")) as store:
        assert store.get(1).status == ("done" if unchecked else "queued")
