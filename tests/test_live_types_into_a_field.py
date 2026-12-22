"""Live writes into a text field of the shared app by its number, as the
planner does. On Windows and Linux a line in the background has no keyboard of
its own: a click on a field and text without one can both be lost."""

from __future__ import annotations

import asyncio
import re
from types import SimpleNamespace

import pytest
from brain_host import as_brain_host
from test_live import jpeg

from freefall.config import Config
from freefall.elements import parse_table
from freefall.live.agent import LiveAgent, typed_into
from freefall.live.resolve import pick_field
from freefall.server.session import Session
from freefall.types import Frame


@pytest.fixture(autouse=True)
def windows_brain(monkeypatch):
    as_brain_host(monkeypatch, "windows")


def control(role, title, y, **more):
    return dict(role=role, title=title, x=100, y=y, w=300, h=24, **more)


FORM = [
    control("text", "Name", 40),
    control("field", "Name", 80, value="Ann"),
    control("field", "Email", 120),
    control("button", "Save", 160),
]


class Form:
    """A client that shares one app with a few controls, and does what the
    Windows one does: a number counts in its own list, and `press ctrl+a` only
    for the `type #N` right after it in the same call."""

    def __init__(self, controls=FORM, *, stop_after=None, answer=False):
        cfg = Config(provider="fake:scripted", decider="local", grounder="", live_provider="fake:fixture")
        s = self.s = Session(cfg)
        s.local, s.mode, s.platform, s.target_app = False, "background", "windows", "Form"
        s.modes, s.capabilities = {"background"}, {"ax.query", "ax.elements"}
        s.ax_query, s.request = self.ax_query, self.request
        self.stop_after, self.answer = stop_after, answer
        self.texts, self.sent, self.questions, self.lists = {}, [], [], 0
        self.show(controls)

    def show(self, controls):
        self.lists += 1
        self.controls = [dict(c, n=n) for n, c in enumerate(controls, 1)]
        self.texts = {c["title"]: self.texts.get(c["title"], c.get("value", "")) for c in controls}
        s = self.s
        s.ring.push(Frame(jpeg(), 1280, 831, s.clock.now()))
        seq = s.ring.newest().seq
        s.elements.put(
            parse_table(dict(table=f"l{self.lists}", frame_seq=seq, frame=[1280, 831], elements=self.controls))
        )

    async def ax_query(self):
        return [dict(c) for c in self.controls]

    async def request(self, key, kind, timeout, **data):
        if kind == "confirm.request":
            self.questions.append(data["summary"])
            return self.answer
        assert kind == "computer.commands", kind
        [cmd] = data["cmds"]
        line = cmd["line"]
        if self.stop_after and re.match(self.stop_after, line):
            self.s.brain_now.interrupted.set()
        if at := cmd.get("element"):
            if at["table"] != f"l{self.lists}":
                return {"ok": False, "error": "stale_target"}
            c = self.controls[at["n"] - 1]
            if line.startswith("type"):
                new = line.split(" ", 2)[2][1:-1]
                self.texts[c["title"]] = new if self.sent[-1:] == ["press ctrl+a"] else self.texts[c["title"]] + new
        self.sent.append(line)
        return {"ok": True}

    async def act(self, *lines, find=None, planner=False):
        s = self.s
        brain = s.brain

        def keep(*a, **k):
            s.brain_now = brain(*a, **k)
            return s.brain_now

        s.brain = keep
        if planner:
            return await s.brain().raw(list(lines))
        await s.live_start()
        try:
            if find:
                assert (await s.live.tool_find(find))["ref"] == "t1"
            return await s.live.tool_act(list(lines))
        finally:
            await s.live_stop()


def run(form, *lines, **more):
    return asyncio.run(form.act(*lines, **more))


def test_text_goes_to_the_named_field_without_a_click():
    form = Form()
    result = run(form, 'type @"Email" "bob@example.com"', 'click @"Save"')
    assert result["ok"] and form.sent == ['type #3 "bob@example.com"', "click 250 172"]
    assert form.texts["Email"] == "bob@example.com" and form.texts["Name"] == "Ann"
    # Live hears its own words back, it has no numbers.
    assert result["done"][0] == 'type @"Email" "bob@example.com" (ok)'


def test_a_select_all_goes_out_with_the_field_it_is_for():
    form = Form()
    result = run(form, "press ctrl+a", 'type @"the name field" "Bob"')
    assert result["ok"] and form.sent == ["press ctrl+a", 'type #2 "Bob"']
    assert form.texts["Name"] == "Bob" and len(result["done"]) == 2


@pytest.mark.parametrize("line", ['type @t1 "Bob"', "type @t1 'Bob'"])
def test_a_ref_works_too(line):
    form = Form()
    assert run(form, line, find="Name field")["ok"] and form.texts["Name"] == "AnnBob"


@pytest.mark.parametrize("field", ["Phone", "Save", "Password"])
def test_a_field_that_is_not_there_gets_nothing(field):
    form = Form()
    result = run(form, "press ctrl+a", f'type @"{field}" "12"', 'click @"Save"')
    assert not result["ok"] and form.sent == []
    assert "'Name', 'Email'" in result["error"]


def fields(*names):
    return Form([control("field", name, 80 + 40 * i) for i, name in enumerate(names)])


@pytest.mark.parametrize(
    "said, names, number",
    [
        ("To", ["Topic", "To"], 2),
        ("the to field", ["To", "Topic"], 1),
        ("Name", ["First name", "Name"], 2),
        ("confirm email field", ["Email", "Confirm email"], 2),
        ("email field", ["Confirm email", "Email"], 2),
        ("search box", ["Search", "Search in page"], 1),
        # A word of the name, and a count.
        ("last name", ["Your last name", "Your first name"], 1),
        ("first name", ["Last name", "First name"], 2),
        ("second Address", ["Address", "Address"], 2),
        ("first address", ["Address", "Address"], 1),
        ("subject", ["Subject line", "To"], 1),
    ],
)
def test_the_field_that_was_named_gets_the_text(said, names, number):
    form = fields(*names)
    result = run(form, f'type @"{said}" "x"')
    assert result["ok"] and form.sent == [f'type #{number} "x"']


@pytest.mark.parametrize(
    "said, names",
    [
        ("name", ["First name", "Last name"]),
        ("the name field", ["First name", "Last name"]),
        ("email", ["Confirm email", "Email address"]),
        ("Address", ["Address", "Address"]),
        ("first name", ["Billing first name", "Shipping first name"]),
    ],
)
def test_a_name_that_fits_several_fields_writes_nothing(said, names):
    form = fields(*names)
    result = run(form, "press ctrl+a", f'type @"{said}" "x"')
    assert not result["ok"] and form.sent == [] and result["done"] == []
    assert ", ".join(map(repr, names)) in result["error"] and "second" in result["error"]
    assert "press ctrl+a" in result["note"]


class Moves(Form):
    """The list changes right after the select-all."""

    async def request(self, key, kind, timeout, **data):
        answer = await super().request(key, kind, timeout, **data)
        if self.sent == ["press ctrl+a"] and self.lists == 1:
            self.show([control("field", "Phone", 60), *FORM])
        return answer


def test_live_is_told_to_select_again_when_only_that_got_through():
    form = Moves()
    result = run(form, "press ctrl+a", 'type @"Name" "Bob"')
    assert not result["ok"] and form.texts["Name"] == "Ann" and form.sent == ["press ctrl+a"]
    # The status keeps its own end, act_failed and act_denied read that.
    assert result["error"] == 'type @"Name" "Bob" (error: stale_target)' and "press ctrl+a" in result["note"]


def test_no_such_note_without_a_select_all_or_after_a_no():
    gone = Form(FORM[:1])
    assert "note" not in run(gone, 'type @"Name" "Bob"')
    asked = Form([control("field", "Send to", 80)])
    result = run(asked, "press ctrl+a", 'type @"Send to" "Bob"')
    assert len(asked.questions) == 1 and not result["ok"] and "note" not in result


def test_an_app_that_refuses_the_select_all_is_not_asked_for_it_again():
    form = Form()
    request = form.request

    async def refuses(key, kind, timeout, **data):
        if kind == "computer.commands" and data["cmds"][0]["line"] == "press ctrl+a":
            return {"ok": False, "error": "denied: background_modifiers"}
        return await request(key, kind, timeout, **data)

    form.s.request = refuses
    result = run(form, "press ctrl+a", 'type @"Name" "Bob"')
    assert not result["ok"] and form.sent == [] and "note" not in result


def test_a_line_that_may_have_run_is_told_in_lives_own_words():
    form, told = Form(), []
    request = form.request

    async def cut(key, kind, timeout, **data):
        told.append(form.s.live._what_ran()["unsure"])
        return await request(key, kind, timeout, **data)

    form.s.request = cut
    assert run(form, 'type @"Email" "x"')["ok"]
    assert told == ['type @"Email" "x": may have run, look first']


def test_a_list_that_changed_meanwhile_gives_the_new_number():
    form = Form()

    async def changes():
        # One more field shows up while the client answers.
        if form.lists == 1:
            form.show([control("field", "Phone", 60), *FORM])
        return await form.ax_query()

    form.s.ax_query = changes
    assert run(form, 'type @"Email" "x"')["ok"]
    assert form.sent == ['type #4 "x"'] and form.texts["Email"] == "x"


def test_a_field_that_never_comes_into_the_list_is_said():
    form = Form()

    async def elsewhere():
        return [dict(control("field", "Name", 300), n=9)]

    form.s.ax_query = elsewhere
    result = run(form, 'type @"Name" "Bob"')
    assert not result["ok"] and "not in the app's list" in result["error"] and form.sent == []


def test_a_stop_between_the_two_lines_writes_nothing():
    form = Form(stop_after="press ctrl")
    result = run(form, "press ctrl+a", 'type @"Name" "Bob"')
    assert not result["ok"] and form.sent == ["press ctrl+a"] and form.texts["Name"] == "Ann"


@pytest.mark.parametrize("answer", [False, True])
@pytest.mark.parametrize(
    "title, text",
    [("Name", "Bob"), ("Email", "a b"), ("Message", "hi\\n"), ("Card number", "4111"), ("Send to", "Bob"), ("", "x")],
)
def test_it_asks_exactly_when_the_planners_same_lines_ask(title, text, answer):
    shown = [control("field", title, 80, id="memo")]
    said = title or "memo"
    live, plan = Form(shown, answer=answer), Form(shown, answer=answer)
    result = run(live, "press ctrl+a", f'type @"{said}" "{text}"')
    done = run(plan, "press ctrl+a", f'type #1 "{text}"', planner=True)
    assert (live.questions, live.sent) == (plan.questions, plan.sent)
    assert result["ok"] == done[-1].endswith("(ok)")


def test_a_risky_line_does_ask():
    form = Form([control("field", "Send to", 80)])
    result = run(form, 'type @"Send to" "Bob"')
    assert len(form.questions) == 1 and form.sent == [] and not result["ok"]


def test_a_line_break_goes_into_the_field_as_text():
    """The client writes it into the numbered field and presses no key, so
    nothing is sent and there is nothing to ask."""
    form = Form([control("field", "Message", 80)])
    result = run(form, 'type @"Message" "hi\\n"')
    assert result["ok"] and form.questions == [] and form.sent == ['type #1 "hi\\n"']


@pytest.mark.parametrize(
    "line, want",
    [
        ('type @"Name" "Bob"', ("Name", None, '"Bob"')),
        ("type @'Name' \"it's @t1\"", ("Name", None, '"it\'s @t1"')),
        ('type @t12 "Bob"', (None, "t12", '"Bob"')),
        ("type @t1 hello", None),
        ('type "@t1 hello"', None),
        ('type "ping @t1"', None),
        ('type @"Name"', None),
        ('say @"Name" "Bob"', None),
        ('click @"Name"', None),
    ],
)
def test_only_a_target_and_quoted_text_is_a_field(line, want):
    assert typed_into(line) == want


@pytest.mark.parametrize(
    "mode, platform, told",
    [
        ("background", "windows", True),
        ("background", "linux", True),
        ("drive", "windows", False),
        ("background", "macos", False),
    ],
)
def test_live_is_told_where_it_matters(mode, platform, told):
    async def go():
        got = []

        async def connect(system, tools):
            got.append(system)

        async def idle(*_):
            pass

        backend = SimpleNamespace(connect=connect, full_duplex=False)
        s = SimpleNamespace(mode=mode, platform=platform, clock=SimpleNamespace(now=lambda: 0.0))
        agent = LiveAgent(s, backend, None, None)
        agent._events = agent._frames = agent._audio = agent._audio_warnings = idle
        await agent.start()
        await asyncio.gather(*agent.loops)
        return got[0]

    assert ('type @"the field" "text"' in asyncio.run(go())) == told


def test_a_select_all_alone_is_answered_in_lives_own_words():
    form = Form()
    result = run(form, 'click @"Name field"', "press ctrl+a", 'type "Bob"')
    assert not result["ok"] and form.texts["Name"] == "Ann" and len(form.sent) == 1
    assert 'type @"the field" "text"' in result["error"] and "#N" not in result["error"]


@pytest.mark.parametrize("role", ["field", "AXTextField"])
@pytest.mark.parametrize(
    "said, names, wanted",
    [
        ("last name", ["First name", "Surname"], None),
        ("first name", ["Last name", "Forename"], None),
        ("last name", ["First name", "Last name"], "Last name"),
        ("email address", ["Street address", "Phone"], None),
        ("address bar", ["Address and search bar", "Search"], "Address and search bar"),
        ("address bar", ["Address", "Phone"], "Address"),
        ("subject line", ["To", "Subject"], "Subject"),
        ("address line 2", ["Address line 1", "Address line 2"], "Address line 2"),
    ],
)
def test_a_name_that_fits_only_by_half_is_no_field(role, said, names, wanted):
    found, several = pick_field(said, [control(role, name, 40 * n) for n, name in enumerate(names)])
    assert (found and found["title"], several) == (wanted, [])


@pytest.mark.parametrize("role", ["field", "AXTextField"])
def test_an_address_bar_beside_an_address_is_asked_about(role):
    both = [control(role, name, 40 * n) for n, name in enumerate(["Address", "Address and search bar"])]
    assert pick_field("address bar", both) == (None, both)
