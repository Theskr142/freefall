"""Guide mode opening an app the person asked for (guide_open.py).

No TCP, no model calls, no OS input: the planner is scripted and the test
plays the client, which is the side that asks the person and opens the app.
"""

import asyncio
from contextlib import asynccontextmanager
from types import SimpleNamespace

import pytest

from freefall import guide_open
from freefall.brain.prompt import system_prompt
from freefall.commands import GUIDE_VERBS, MUTATING, VERBS, Command, parse_line
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.server import Hub
from freefall.server.dispatch import WireSink

from brain_host import as_brain_host
from test_elements import FIELD, H, SEARCH, W, table
from test_guide import ACTING, guide_brain
from test_server import frame, send, until
from ws_test_server import socket_dir, ws_connection

OPEN = 'open "Calculator"'
ASKED = "open the calculator and show me how to add"
# Every verb that acts on the computer, by name. `open` is the only one Guide may
# send, and only through guide_open.py.
ACTING_VERBS = {
    "move", "click", "double", "drag", "scroll", "type", "press", "hold", "release", "copy", "point",
    "el_press", "el_type", "el_focus", "focus",
}  # fmt: skip


@pytest.fixture(autouse=True)
def _mac_brain(monkeypatch):
    as_brain_host(monkeypatch, "macos")


def cmd(line):
    parsed = parse_line(line, width=W, height=H, elements=table(FIELD, SEARCH))
    assert isinstance(parsed, Command), parsed
    return parsed


# ------------------------------------------------------------------ the rule
@pytest.mark.parametrize(
    ("name", "request_text"),
    [
        ("Calculator", ASKED),
        ("Google Chrome", "open chrome please"),
        ("Visual Studio Code", "start Code"),
        ("PowerPoint", "can you open power point"),
        ("VS Code", "open vscode"),
        ("Notepad++", "Open NOTEPAD++"),
        ("Paint.NET", "open paint.net"),
        ("Rechner", "öffne den Rechner"),
        ("計算機", "計算機を開いて"),
        ("To Do", "open to do and add milk"),
        ("Microsoft To Do", "open to do and add milk"),
        ("Get Help", "open Get Help"),
        ("Snipping Tool", "open the snipping thing"),
    ],
)
def test_an_app_the_person_named_may_open(name, request_text):
    assert guide_open.refusal(Command("open", {"text": name}, ""), request_text, 0) is None


@pytest.mark.parametrize(
    ("name", "request_text"),
    [
        ("Terminal", ASKED),
        ("Microsoft Excel", "open microsoft word"),  # the vendor's name tells no app
        ("Windows App", "open the windows app"),
        ("Edge", "what does this page say about knowledge"),
        ("Calculator", ""),
        ("Calculator", "?!"),
        ("Get Help", "help me fill in this form"),
        ("Quick Assist", "a quick question about this page"),
        ("Snipping Tool", "which tool cuts this picture"),
    ],
)
def test_an_app_the_person_did_not_name_stays_closed(name, request_text):
    assert guide_open.refusal(Command("open", {"text": name}, ""), request_text, 0) is not None


@pytest.mark.parametrize(
    "name",
    [
        r"C:\Windows\System32\calculator.exe",
        "/usr/bin/calculator",
        r"..\calculator",
        "https://calculator.example",
        "mailto:calculator@example.com",
        "calculator://run",
        "shell:calculator",
        "calculator /c start",
        'calculator" "x',
        "calculator | more",
        "calculator; ls",
        "calculator > out",
        "%calculator%",
        "$calculator",
        "`calculator`",
        "-calculator",
        " calculator",
        "calculator\n",
        "calculator\u202e",
        "calculator" * 7,
        "",
        None,
    ],
)
def test_only_a_plain_app_name_is_sent(name):
    line = Command("open", {"text": name}, "")
    assert guide_open.refusal(line, "open calculator x more start out", 0) == guide_open.NOT_A_NAME


def test_one_open_line_a_request():
    assert guide_open.refusal(cmd(OPEN), ASKED, 0) is None
    assert guide_open.refusal(cmd(OPEN), ASKED, 1) == guide_open.ONCE


# --------------------------------------------- every other verb stays refused
def test_the_acting_verbs_are_all_listed():
    """A verb added later belongs in one of the lists, and is refused until then."""
    parsed = {cmd(line).verb for line in ACTING}
    assert parsed <= ACTING_VERBS and MUTATING - {"open"} <= ACTING_VERBS
    assert set(VERBS) <= ACTING_VERBS | GUIDE_VERBS | {"open", "ink"}
    assert "open" not in GUIDE_VERBS and not ACTING_VERBS & GUIDE_VERBS


@pytest.mark.parametrize("verb", sorted(ACTING_VERBS) + ["a_verb_added_later"])
def test_no_other_verb_passes_in_the_loop_or_at_the_wire(verb):
    line = Command(verb, {"text": "Calculator"}, f'{verb} "Calculator"')
    assert guide_open.refusal(line, ASKED, 0) == guide_open.NOT_ENABLED
    brain, _ = guide_brain("")
    brain.cfg.guide_open = ASKED
    assert brain.refuses(line)
    assert wire(line)[0].error.startswith("guide_mode")


def test_every_acting_line_is_refused_when_open_is_allowed():
    script = "\n".join(ACTING + ['say "Here."']) + "\n"
    brain, rec = guide_brain(script, elements=table(FIELD, SEARCH))
    brain.cfg.guide_open = ASKED
    asyncio.run(brain.run(ASKED))
    assert rec.seen == ['say "Here."']
    assert len([c for c in brain.confirmed if "refused: guide mode never acts" in c]) == len(ACTING)


def wire(*lines, request=ASKED, local=False):
    """What a WireSink answers and sends for these lines in Guide."""
    sent = []

    async def ask(key, kind, timeout, **data):
        sent.append((kind, timeout, data["cmds"][0]["line"]))
        return dict(ok=True)

    async def label(_):
        pass

    now = SimpleNamespace(now=lambda: 0.0)
    s = SimpleNamespace(
        mode="guide", local=local, cmd_id="c_1", scripted_ok=lambda mode: True, validate_mode=lambda mode: None,
        ring=SimpleNamespace(newest=lambda: None), clock=now, label=label, frame_hold=lambda f: None, request=ask,
        acted=[], action_times=[], unanswered=[], platform="windows",
    )  # fmt: skip
    sink = WireSink.__new__(WireSink)
    sink.s, sink.scripted, sink.stopping, sink.releasing = s, False, lambda: False, lambda: False
    if request:
        sink.guide_open = request
    f = SimpleNamespace(seq=1, t=0.0, width=W, height=H, meta={})

    async def run():
        return [await sink.execute(line, f) for line in lines]

    results = asyncio.run(run())
    wire.sent = sent
    return results


def test_the_wire_checks_open_on_its_own():
    first, again = wire(cmd(OPEN), cmd(OPEN))
    assert first.error is None and again.error.startswith("guide_mode")
    assert wire.sent == [("computer.commands", guide_open.ACK_TIMEOUT_S, OPEN)]
    for line, options in [
        (OPEN, dict(request="")),
        (OPEN, dict(local=True)),
        ('open "Terminal"', {}),
        ('open "https://calculator.example"', {}),
    ]:
        assert wire(cmd(line), **options)[0].error.startswith("guide_mode"), line
        assert wire.sent == []


# -------------------------------------------------------------------- a run
def test_open_gets_another_turn_then_the_answer_ends_the_run():
    brain, rec = guide_brain([OPEN + "\n", 'say "Press 1, plus, 2."\npoint 40 18\n'])
    brain.cfg.guide_open = ASKED
    result = asyncio.run(brain.run(ASKED))
    assert result.status == "done" and result.turns == 2
    assert rec.seen == [OPEN, 'say "Press 1, plus, 2."', "point 40 18"]


def test_opening_the_app_is_not_judged_as_the_whole_answer():
    """After an action the other modes ask a small model whether the task is
    done, which could end the run before Guide has shown anything."""
    brain, rec = guide_brain([OPEN + "\n", 'say "Press 1, plus, 2."\n'])
    brain.cfg.guide_open, brain.decider = ASKED, object()

    async def judged():
        raise AssertionError("asked step_done in Guide")

    brain._early_done = judged
    result = asyncio.run(brain.run(ASKED))
    assert result.status == "done" and rec.seen[-1] == 'say "Press 1, plus, 2."'


def test_a_second_open_is_refused_and_the_model_told():
    brain, rec = guide_brain([f'{OPEN}\nopen "Terminal"\n{OPEN}\n', 'say "Here it is."\n'])
    brain.cfg.guide_open = ASKED + " and the terminal"
    asyncio.run(brain.run(ASKED))
    assert rec.seen == [OPEN, 'say "Here it is."']
    assert guide_open.ONCE in brain.provider.calls[1]["messages"][1].content


def test_without_it_the_prompt_and_the_refusal_are_as_before():
    assert system_prompt(guide=True) == system_prompt(guide=True, guide_open=False)
    assert "open " not in "\n".join(line[:5] for line in system_prompt(guide=True).splitlines())
    assert system_prompt(guide_open=True) == system_prompt()  # nothing outside Guide
    allowed = system_prompt(guide=True, guide_open=True)
    assert 'open "App Name"' in allowed and "never click or type" in allowed
    brain, rec = guide_brain([OPEN + "\n", 'say "Open it from the menu."\n'])
    asyncio.run(brain.run(ASKED))
    assert rec.seen == ['say "Open it from the menu."']
    assert (
        f"{OPEN} refused: Guide mode never acts. Show it with point, circle or arrow and let the user do it."
        in brain.provider.calls[1]["messages"][1].content
    )


# --------------------------------------------------------------- the session
@asynccontextmanager
async def guide(monkeypatch, script=(), capabilities=("app.open",), scripted=False):
    planner = FakeProvider(script=list(script))
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)
    monkeypatch.setattr("freefall.server.session.scripted", lambda spec: scripted)
    hub = Hub(Config(provider="fake", decider="fake", stt="fake:search"))
    with socket_dir() as tmp:
        async with ws_connection(hub.websocket, tmp + "/ws") as ws:
            await send(
                ws, "session.create", mode="guide", modes=["dry-run", "background", "guide"],
                capabilities=list(capabilities), platform="macos",
            )  # fmt: skip
            await until(ws, "session.created")
            await ws.send(frame())
            await send(ws, "media.frame.meta", seq=17, display=7)
            s = next(iter(hub.sessions))
            await s.ring.wait_first()
            yield ws, s, planner


async def answer(ws, error=None):
    c = (await until(ws, "computer.commands"))["cmds"][0]
    reply = dict(cmd_id=c["cmd_id"], at=1, ok=error is None) | (dict(error=error) if error else {})
    await send(ws, "computer.command.results", results=[reply])
    return c


SCRIPT = [OPEN + "\n", 'say "Press 1, plus, 2."\n']


def test_the_client_gets_one_open_line_in_guide(monkeypatch):
    async def run():
        async with guide(monkeypatch, SCRIPT) as (ws, s, planner):
            await send(ws, "input.text.append", text=ASKED)
            c = await answer(ws)
            assert c["line"] == OPEN and c["mode"] == "guide"
            assert (await answer(ws))["line"] == 'say "Press 1, plus, 2."'
            await asyncio.wait_for(s.job, 5)
            assert [a[1] for a in s.acted] == ["open"]
            assert 'open "App Name"' in planner.calls[0]["messages"][0].content

    asyncio.run(run())


@pytest.mark.parametrize("error", ["open_declined: no", "open_not_found: no", "open_refused: no"])
def test_guide_goes_on_when_nothing_opened(monkeypatch, error):
    async def run():
        script = [f'{OPEN}\nsay "It is open."\n', 'say "Look in the Start menu."\n']
        async with guide(monkeypatch, script) as (ws, s, p):
            await send(ws, "input.text.append", text=ASKED)
            assert (await answer(ws, error))["line"] == OPEN
            # The line planned after it does not claim that the app opened.
            assert (await answer(ws))["line"] == 'say "Look in the Start menu."'
            await asyncio.wait_for(s.job, 5)
            assert guide_open.FAILED in p.calls[1]["messages"][1].content and not s.acted

    asyncio.run(run())


def test_open_said_on_its_own_goes_to_the_client(monkeypatch):
    async def run():
        async with guide(monkeypatch) as (ws, s, planner):
            await send(ws, "input.text.append", text="open calculator")
            assert (await answer(ws))["line"] == 'open "calculator"'
            await asyncio.wait_for(s.job, 5)
            assert not planner.calls
            await send(ws, "input.text.append", text="open calculator")
            await answer(ws, "open_declined: no")
            assert "did not agree" in (await until(ws, "error", code="instant"))["message"]
            await asyncio.wait_for(s.job, 5)
            await send(ws, "input.text.append", text="open example.com")
            assert "Guide" in (await until(ws, "error", code="instant"))["message"]  # `until`: no command went out

    asyncio.run(run())


@pytest.mark.parametrize(
    ("options", "how"),
    [
        (dict(capabilities=()), "typed"),
        (dict(scripted=True), "typed"),
        ({}, "replay"),
        ({}, "start"),
        ({}, "instant"),
        ({}, "act"),
    ],
)
def test_no_open_line_without_the_capability_or_the_person(monkeypatch, options, how):
    """An older client, the demo planner, a History replay, an MCP or Live
    request and direct lines: as before, nothing goes to the client."""

    async def run():
        async with guide(monkeypatch, [OPEN + "\n"] * 9, **options) as (ws, s, planner):
            if how == "act":
                assert await s.call("act", lines=[OPEN]) == [f"{OPEN} (refused: guide mode never acts)"]
            elif how in ("start", "instant"):  # `instant` is matched without a model
                await s.start(ASKED if how == "start" else "open calculator")
            else:
                await send(ws, "input.text.append", text=ASKED, replay=how == "replay")
                await until(ws, "task.updated")
            if how != "act":
                await asyncio.wait_for(s.job, 10)
            if how not in ("act", "instant"):
                assert planner.calls and 'open "App Name"' not in planner.calls[0]["messages"][0].content
            assert not s.acted and s.serial == 0

    asyncio.run(run())


def test_other_modes_never_get_the_guide_rule(monkeypatch):
    async def run():
        async with guide(monkeypatch) as (_, s, _planner):
            assert s.brain(person=ASKED).cfg.guide_open == ASKED
            s.mode = "dry-run"
            assert s.brain(person=ASKED).cfg.guide_open == ""

    asyncio.run(run())


def test_stop_while_the_person_is_asked_ends_the_run(monkeypatch):
    async def run():
        async with guide(monkeypatch, SCRIPT) as (ws, s, planner):
            await send(ws, "input.text.append", text=ASKED)
            await until(ws, "computer.commands")
            await s.stop()
            assert s.job.done() and len(planner.calls) == 1 and not s.acted

    asyncio.run(run())
