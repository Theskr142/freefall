"""A task that crashes on a Freefall bug says where in brain.log: the module,
line and function, never a file path (public #1226 had only
"Task failed: KeyError: 'cmd_id'" and no way to tell which line raised it).
The overlay and History keep the one-line message."""

import asyncio
import inspect
import pathlib
import re
from unittest.mock import AsyncMock

import httpx
import pytest

from freefall import clock
from freefall.brain import loop, stream_guard
from freefall.brain.loop import Brain, RunResult
from freefall.clock import ActionTiming
from freefall.config import Config
from freefall.providers.base import ProviderError
from freefall.providers.fake import FakeProvider
from freefall.server import dispatch
from freefall.server.session import Session, crash_site
from freefall.types import Frame

SITE = re.compile(r"freefall(\.\w+)+:\d+ in [\w.<>]+")


def _line_of(func, text):
    """The file line in `func` that holds `text`."""
    lines, start = inspect.getsourcelines(func)
    return start + next(i for i, line in enumerate(lines) if text in line)


def _raises_in(module: str, filename: str, body: str) -> BaseException:
    """An exception raised by code that runs as `module`, compiled as if it
    came from `filename`."""
    scope = {"__name__": module}
    exec(compile(body, filename, "exec"), scope)
    try:
        scope["go"]()
    except Exception as exc:
        return exc
    raise AssertionError("no exception")


# ------------------------------------------------------------- the site alone


def test_the_site_is_the_module_line_and_function_without_a_path(tmp_path):
    where = str(tmp_path / "Private Name" / "src" / "freefall" / "server" / "dispatch.py")
    body = "class Brain:\n    def report(self, extra):\n        return extra['cmd_id']\n\ndef go():\n    Brain().report({})\n"
    # Coverage reports on freefall modules, so this one needs its file.
    pathlib.Path(where).parent.mkdir(parents=True)
    pathlib.Path(where).write_text(body, encoding="utf-8")
    exc = _raises_in("freefall.server.dispatch", where, body)
    assert isinstance(exc, KeyError)
    site = crash_site(exc)
    assert site == "freefall.server.dispatch:3 in Brain.report"
    assert "Private Name" not in site and str(tmp_path) not in site
    assert "/" not in site and "\\" not in site


def test_the_innermost_freefall_frame_wins_and_a_library_below_it_is_not_named(tmp_path):
    import json

    scope = {"__name__": "freefall.providers.example", "json": json}
    body = "def parse(text):\n    return json.loads(text)\n\ndef go():\n    parse('{')\n"
    exec(compile(body, "<example>", "exec"), scope)
    with pytest.raises(json.JSONDecodeError) as caught:
        scope["go"]()
    assert crash_site(caught.value) == "freefall.providers.example:2 in parse"


def test_no_freefall_frame_names_nothing(tmp_path):
    exc = _raises_in("someone.else", str(tmp_path / "x.py"), "def go():\n    raise ValueError('x')\n")
    assert crash_site(exc) == ""
    assert crash_site(ValueError("never raised")) == ""


def test_a_name_that_only_starts_like_freefall_is_not_ours(tmp_path):
    exc = _raises_in("freefallish.tool", str(tmp_path / "x.py"), "def go():\n    raise ValueError('x')\n")
    assert crash_site(exc) == ""


# ------------------------------------------------ a real app session's task


def _session():
    s = Session(Config(provider="fake", decider="fake"))
    s.local = False
    s.mode, s.consent, s.modes = "dry-run", True, {"dry-run", "background", "drive"}
    s.ring.push(Frame(b"test", 80, 60, 0))
    s.emit = AsyncMock()
    return s


async def _acked(key, kind, timeout, *, cmds):
    return {"ok": True}


def _plan(s, script, request=_acked):
    async def go():
        s.request = request
        b = s.brain(planning=True, model=FakeProvider(script=script))
        task = s.tasks.add("open Notepad and type hello", activate=True)
        s.current = task.id
        try:
            await s.plan(b, task)
            errors = [c.kwargs for c in s.emit.await_args_list if c.args == ("error",)]
            return errors, s.tasks.notes(task.id)
        finally:
            await s.close()

    return asyncio.run(go())


def test_a_crash_after_the_run_names_where_it_raised(monkeypatch, capsys):
    """A fault in the clock report that runs after the run ends the task (as
    public #1226's missing command id once did): here an app-response time
    that is not a number."""

    async def run_leaving_a_bad_timing(self, task):
        timing = ActionTiming(1, 1, "click 10 10", 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        timing.extra["cmd_id"] = "c1"
        timing.app_response_t = "0.1"
        self.timings.append(timing)
        return RunResult("done", summary="typed hello")

    monkeypatch.setattr(Brain, "run", run_leaving_a_bad_timing)
    errors, notes = _plan(_session(), 'done "x"\n')
    assert [e["code"] for e in errors] == ["task"]
    message = errors[0]["message"]
    assert message.startswith("Task failed: TypeError") and not SITE.search(message)
    assert notes == [message]  # History: the message alone
    line = _line_of(clock.ms, "return round(")
    err = capsys.readouterr().err
    assert f"task 1 failed: {message} (at freefall.clock:{line} in ms)" in err


def test_a_crash_during_a_turn_names_where_it_raised(capsys):
    """A client reply Freefall cannot read (here a list, not an object) fails
    the turn; the loop keeps only the error text for the task."""

    async def request(key, kind, timeout, *, cmds):
        return ["ok"]

    errors, notes = _plan(_session(), "click 10 10\n", request)
    message = "Task failed: AttributeError: 'list' object has no attribute 'get'"
    assert errors == [{"code": "error", "message": message}]
    assert notes == [message]
    line = _line_of(dispatch.WireSink.execute, "if not reply or reply.get(")
    err = capsys.readouterr().err
    assert f"turn 1 raised AttributeError at freefall.server.dispatch:{line} in WireSink.execute" in err
    assert f"task 1 error: {message}" in err
    assert err.index("turn 1 raised") < err.index("task 1 error")


@pytest.mark.parametrize("owner", [loop.LineParser, stream_guard.StreamGuard])
def test_a_bug_reading_the_reply_still_gets_its_site(monkeypatch, capsys, owner):
    """The loop counts every error of the stream as the model's, also a bug
    in the line parser or the stream guard. That is Freefall's to locate."""

    def feed(self, chunk):
        return {}["missing"]

    monkeypatch.setattr(owner, "feed", feed)
    errors, _ = _plan(_session(), "click 10 10\n")
    # The wording blames the model, as on main: only brain.log changes here.
    assert errors == [{"code": "error", "message": "Model call failed (fake:scripted): KeyError: 'missing'"}]
    err = capsys.readouterr().err
    assert re.search(r"turn 1 raised KeyError at freefall\.brain\.loop:\d+ in Brain\._turn", err), err


def _failing_provider(module, error, library=False):
    """A FakeProvider whose stream raises `error`, defined as if in `module`.
    With `library`, a function outside Freefall raises it, as httpx raises a
    ConnectError in httpx._transports under the adapter."""
    scope = {"__name__": module, "FakeProvider": FakeProvider, "httpx": httpx, "ProviderError": ProviderError}
    raising = f"raise {error}"
    if library:
        lib = {"__name__": "transportlib", "httpx": httpx}
        exec(compile(f"def send():\n    raise {error}\n", "transportlib.py", "exec"), lib)
        scope["send"], raising = lib["send"], "send()"
    body = f"class Failing(FakeProvider):\n    async def stream(self, *args, **kwargs):\n        {raising}\n        yield\n"
    exec(compile(body, "<failing>", "exec"), scope)
    return scope["Failing"](script="")


def _plan_with(model):
    async def go():
        s = _session()
        b = s.brain(planning=True, model=model)
        task = s.tasks.add("open Notepad", activate=True)
        s.current = task.id
        try:
            await s.plan(b, task)
            return [c.kwargs for c in s.emit.await_args_list if c.args == ("error",)]
        finally:
            await s.close()

    return asyncio.run(go())


@pytest.mark.parametrize(
    "module, error, library, shown",
    [
        (
            "freefall.providers.example",
            "ProviderError('HTTP 429 from api.example.com: rate limited')",
            False,
            "HTTP 429 from api.example.com: rate limited",
        ),
        # Transport errors leave the adapter unwrapped (providers/_http.py),
        # raised inside the HTTP library.
        (
            "freefall.providers.example",
            "httpx.ConnectError('connection refused')",
            True,
            "ConnectError: connection refused",
        ),
    ],
)
def test_a_failed_model_call_adds_no_site(capsys, module, error, library, shown):
    """A model's failure names the model already; where the adapter raised
    is not a Freefall bug to locate."""
    errors = _plan_with(_failing_provider(module, error, library))
    # The message is the model failure's own (with its next step and retry
    # note), unchanged by this logging.
    assert [e["code"] for e in errors] == ["error"]
    assert errors[0]["message"].startswith("Model call failed (fake:scripted): ")
    assert shown in errors[0]["message"] and not SITE.search(errors[0]["message"])
    err = capsys.readouterr().err
    assert "raised" not in err and not SITE.search(err)


def test_a_bug_in_the_adapters_own_code_gets_its_site(capsys):
    """Not every error of a model call is the model's: one that the adapter's
    own code raises (a reply shape it did not expect) is a Freefall bug."""
    errors = _plan_with(_failing_provider("freefall.providers.example", "KeyError('choices')"))
    assert [e["code"] for e in errors] == ["error"]
    err = capsys.readouterr().err
    assert "turn 1 raised KeyError at freefall.providers.example:3 in Failing.stream" in err, err


def test_a_plain_task_logs_no_site(capsys):
    errors, _ = _plan(_session(), 'done "nothing to do"\n')
    assert errors == []
    assert not SITE.search(capsys.readouterr().err)
