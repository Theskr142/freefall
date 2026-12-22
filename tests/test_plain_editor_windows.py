"""Writing in Notepad, Word and Excel on Windows does not ask. Everything else still does.

Offline: a fake planner and a fake decider that sees no risk, so what is asked
comes from the fixed rules. Every question is answered no, unless a test says `yes`.
"""

import asyncio
import json

import pytest

from freefall.decide.fake import FakeDecider
from freefall.decide.local import LocalDecider
from freefall.commands import parse_line
from freefall.providers.base import ProviderError
from freefall.providers.fake import FakeProvider
from freefall.safety.gate import SafetyGate
from freefall.safety.plain_editor import CELL, NAME_BOX, TEXT, EditingArea, area_kind, plain_cell_text, program

from brain_host import as_brain_host
from test_elements import client, payload, table
from test_server import frame, send


def el(n, role, title, y=4, **kw):
    return dict(n=n, role=role, title=title, x=4, y=y, w=100, h=16, **kw)


NOTE = el(1, "document", "Text editor")
OLD_NOTE = el(1, "field", "Text Editor", id="15")
FIND = el(2, "field", "Find", 24)
WORD = el(1, "field", "Page 1 content", id="Body")
COMMENT = el(2, "field", "Comment", 24)
B2 = el(1, "cell", "B2", id="B2")
BOX = el(2, "combobox", "Name Box", 24, id="NameBox")
BAR = el(3, "field", "Formula Bar", 44, id="FormulaBar")
OK = el(4, "button", "OK", 64, dialog="Find what?")


class Fails(FakeProvider):
    """The second call to the model fails before it says anything."""

    failed = False

    async def stream(self, *a, **kw):
        if self.calls and not self.failed:
            self.failed = True
            raise ProviderError("HTTP 503 from x", status=503)
        async for piece in super().stream(*a, **kw):
            yield piece


class Stalls(FakeProvider):
    """The first reply is still open when its turn is dropped."""

    async def stream(self, *a, **kw):
        first = not self.calls
        async for piece in super().stream(*a, **kw):
            yield piece
        if first:
            await asyncio.sleep(1)
            yield "\n"


async def replay(
    monkeypatch,
    app,
    turns,
    screens,
    *,
    windows=(1,),
    mode="background",
    decider="fake",
    platform="windows",
    cut=False,
    yes=False,
    replan=False,
    planner=FakeProvider,
):
    """Each turn is planned on the next screen of `screens` (the last one stays).
    `replan`: the first turn is dropped while its first line still runs."""
    monkeypatch.setenv("FREEFALL_FAKE_ANSWERS", json.dumps({"risk": 0, "step_done": 0}))
    planner = (Stalls if replan else planner)(script=turns)
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)
    as_brain_host(monkeypatch, platform)
    ran, asked, seq = [], [], 17
    cut = cut if isinstance(cut, tuple) else (cut,)

    async def show(ws, turn):
        els = screens[min(turn, len(screens) - 1)]
        meta = dict(windows=windows[min(turn, len(windows) - 1)])
        await send(ws, "media.frame.meta", seq=seq, display=7, **meta)
        await send(
            ws, "ax.elements", **payload(*els, table=f"t{seq}", seq=seq), truncated=bool(cut[min(turn, len(cut) - 1)])
        )

    async with client(mode=mode, target=app, decider=decider, platform=platform) as (ws, s):
        s.cfg.app_response_timeout_s = 0.05  # the picture never changes here
        await show(ws, 0)
        await asyncio.sleep(0.05)
        await send(ws, "input.text.append", text="Write my list")
        lines = [len(t.strip().splitlines()) for t in turns]
        async with asyncio.timeout(20):
            while True:
                event = json.loads(await ws.recv())
                kind, data = event["type"], event["data"]
                if kind == "computer.commands":
                    for c in data["cmds"]:
                        if replan and not ran:
                            await asyncio.sleep(0.05)  # the lines behind it are planned
                            s.planning.interrupt("needs_replan")
                            await asyncio.sleep(0.05)
                        ran.append(c["line"])
                        await send(ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)])
                        seq += 1
                        await ws.send(frame(seq=seq))
                        await show(ws, sum(len(ran) >= sum(lines[: i + 1]) for i in range(len(lines))))
                elif kind == "confirm.request":
                    asked.append(data["summary"])
                    await send(ws, "confirm.reply", confirm_id=data["confirm_id"], approved=yes)
                elif kind == "task.updated" and data.get("state") in ("done", "failed", "stopped", "cancelled"):
                    return [line for line in ran if not line.startswith("done")], asked


def run(monkeypatch, *a, **kw):
    return asyncio.run(replay(monkeypatch, *a, **kw))


DONE = 'done "ok"\n'
LIST = 'click 20 12\ntype "milk and eggs"\npress enter\ntype "bread\\nbutter and jam\\n"\n'


@pytest.mark.parametrize(
    ("app", "area"),
    [
        ("notepad", NOTE),
        ("Notepad.exe", OLD_NOTE),
        ("WINWORD.EXE", WORD),
        ("excel", B2),
    ],
)
@pytest.mark.parametrize("decider", ["fake", "local"])
def test_writing_a_list_does_not_ask(monkeypatch, app, area, decider):
    ran, asked = run(monkeypatch, app, [LIST, DONE], [[area]], decider=decider)
    assert asked == []
    assert len(ran) == 4


def test_a_later_turn_may_go_on_writing(monkeypatch):
    ran, asked = run(
        monkeypatch, "notepad", ['click 20 12\ntype "milk"\n', 'press enter\ntype "two eggs"\n', DONE], [[NOTE]]
    )
    assert asked == [] and len(ran) == 4


def test_a_click_in_a_dropped_turn_does_not_count(monkeypatch):
    # The box the first click went to has the keys, not the document.
    dropped = 'click 90 90\nclick 20 12\ntype "milk"\n'
    ran, asked = run(monkeypatch, "notepad", [dropped, "press enter\n", DONE], [[NOTE]], replan=True)
    assert ran == ["click 90 90"]
    assert asked == ["press enter (the focused element is unknown)"]


def test_a_model_call_that_failed_once_does_not_forget_the_field(monkeypatch):
    note = el(1, "field", "Note")
    ran, asked = run(monkeypatch, "sticky", ["click 20 12\n", 'type "milk and eggs"\n', DONE], [[note]], planner=Fails)
    assert (ran, asked) == (["click 20 12", 'type "milk and eggs"'], [])


def test_a_number_goes_into_a_cell_through_the_name_box(monkeypatch):
    script = (
        'click 20 32\ntype "B2"\npress enter\ntype "Total cost"\npress enter\ntype "=SUM(A1:A9)*1.2"\npress enter\n'
    )
    ran, asked = run(monkeypatch, "excel", [script, DONE], [[B2, BOX, BAR]])
    assert asked == [] and len(ran) == 7


@pytest.mark.parametrize(
    ("app", "area"),
    [
        ("chrome", NOTE),
        ("outlook", WORD),
        ("slack", NOTE),
        ("notepad++", NOTE),
        ("notepad-chat.exe", NOTE),
        ("code", NOTE),
        ("notepad", FIND | {"n": 1, "y": 4}),
        ("winword", COMMENT | {"n": 1, "y": 4}),
        ("winword", el(1, "document", "Copilot")),
        ("excel", BAR | {"n": 1, "y": 4}),
        ("excel", el(1, "field", "Ask Copilot")),
        ("notepad", NOTE | {"dialog": "Save changes?"}),
    ],
)
def test_enter_anywhere_else_still_asks(monkeypatch, app, area):
    ran, asked = run(monkeypatch, app, ['click 20 12\ntype "ok"\npress enter\n', DONE], [[area]])
    assert asked and asked[0].startswith("press enter"), asked
    assert "press enter" not in ran


@pytest.mark.parametrize(
    "between",
    [
        "press escape",
        "press f10",
        "press space",
        "rightclick 20 12",
        "drag 20 12 60 12",
        "click 20 32",  # the find box
    ],
)
def test_a_line_that_may_leave_the_text_ends_it(monkeypatch, between):
    script = f'click 20 12\ntype "ok"\n{between}\npress enter\n'
    ran, asked = run(monkeypatch, "notepad", [script, DONE], [[NOTE, FIND]])
    assert asked and "press enter" not in ran


def test_with_nothing_clicked_enter_still_asks(monkeypatch):
    ran, asked = run(monkeypatch, "notepad", ['type "ok"\npress enter\n', DONE], [[NOTE]])
    assert asked == ["press enter (the focused element is unknown)"]


@pytest.mark.parametrize(
    ("screen", "windows"),
    [
        ([NOTE, OK], (1, 1)),  # a dialog is up
        ([NOTE], (1, 2)),  # another window of the app opened
        ([FIND], (1, 1)),  # the text is gone
        ([NOTE, el(3, "menuitem", "Paste", 44)], (1, 2)),  # a menu is a window of its own
    ],
)
def test_what_opened_since_the_last_turn_ends_it(monkeypatch, screen, windows):
    turns = ['click 20 12\ntype "milk"\n', "press enter\n", DONE]
    ran, asked = run(monkeypatch, "notepad", turns, [[NOTE], screen], windows=windows)
    assert len(asked) == 1 and "press enter" not in ran


@pytest.mark.parametrize("kw", [dict(platform="linux"), dict(platform="macos")])
def test_only_a_windows_app_that_keeps_input_to_itself(monkeypatch, kw):
    ran, asked = run(monkeypatch, "notepad", ['click 20 12\ntype "ok"\npress enter\n', DONE], [[NOTE]], **kw)
    assert "press enter" not in ran


def test_a_formula_that_reaches_outside_asks_before_it_is_typed(monkeypatch):
    for text in ("=WEBSERVICE(A1)", "=cmd|'/c calc'!A0"):
        ran, asked = run(monkeypatch, "excel", [f'click 20 12\ntype "{text}"\n', DONE], [[B2]])
        assert ran == ["click 20 12"], (text, ran)


def test_a_formula_typed_in_pieces_is_read_as_one(monkeypatch):
    for pieces in (
        ['type "="', 'type "RTD(A1)"'],
        ['type "x"', "press backspace", 'type "=RTD(A1)"'],
        ['type "milk"', "press backspace", 'type "=RT"', 'type "D(A1)"'],
        ['type "="', "click 20 52", "click 20 12", 'type "+RTD(A1)"'],
        ['type "="', "click 20 52", "click 20 12", 'type "RTD(A1)"'],
    ):
        ran, asked = run(monkeypatch, "excel", ["click 20 12\n" + "\n".join(pieces) + "\n", DONE], [[B2, BOX, BAR]])
        assert ran == ["click 20 12", *pieces[:-1]]
        assert asked == [f"{pieces[-1]} (a formula that may reach outside this workbook)"]


@pytest.mark.parametrize(
    "lines",
    [
        # Typed where no cell is known: before the first click, after F2, in the formula bar.
        ['type "=RTD(A1)+"', "click 20 12", "press enter"],
        ["click 20 12", "press f2", 'type "=RTD(A1)+"', "click 20 72", "press enter"],
        ["click 20 52", 'type "="', 'type "RTD(A1)"', "press enter"],
        ["click 20 52", 'type "RTD(A1)"', "press home", 'type "="', "press enter"],
        ['type "="', "press escape", 'type "RTD(A1)"'],
        # Excel shows a message for "=" and goes on with it.
        ["click 20 12", 'type "="', "press enter", 'type "RTD(A1)"'],
        ["click 20 12", 'type "=SUM(1,\\nRTD(A1))"'],
        ["click 20 12", 'type "＝RTD（A1）"'],
        ["click 20 12", 'type "\u200b=RTD(A1)"'],
        ["click 20 12", 'type "=(RTD)(A1)"'],
        ["click 20 12", 'type "=CHOOSE(1,WEBSERVICE) (A1)"'],
        # The client adds the text to what the cell holds.
        ['type #1 "="', 'type #1 "RTD(A1)"'],
        ["click 20 12", 'type "-1\\n"', 'type #1 "*RTD(A1)"'],
        ['type #4 "*RTD(A1)"'],
        # The sign comes from a key, under a held key, or in another box.
        ["click 20 12", "press =", 'type "RTD(A1)"'],
        ["click 20 12", "press shift+=", 'type "RTD(A1)"'],
        ["hold shift", 'type "=RTD(A1)"'],
        ["click 20 52", 'type "*RTD(A1)"'],
        ['type #1 "="', "click 20 12", 'type "RTD(A1)"'],
        ["click 20 32", 'type "B2\\t=RTD(A1)"'],
        ["click 20 12", 'type "\'=RTD(A1)"'],
        ["click 20 12", 'type "=A$"', "press enter", "press enter", 'type "1*RTD(A1)"'],
        ["click 20 12", 'type "x|y"', 'type "z!A0"'],
    ],
)
def test_no_way_around_the_question_for_a_formula(monkeypatch, lines):
    c3 = el(4, "cell", "C3", 64, id="C3", value="-1")
    ran, asked = run(monkeypatch, "excel", ["\n".join(lines) + "\n", DONE], [[B2, BOX, BAR, c3]])
    assert asked and "(a formula that may reach outside this workbook)" in asked[0], asked
    assert ran == lines[: len(ran)] and lines[len(ran)].startswith("type")


def test_ordinary_words_in_excel_are_no_formula(monkeypatch):
    lines = [
        'type #4 "Note (old)"',
        "click 20 12",
        'type "Rent (May)"',
        "press down",
        'type "Food (May)\\nTotal (EUR)\\n"',
    ]
    lines += ['type "=SUM(A1:A3)"', "press tab", 'type "Paid (yes)"']
    ran, asked = run(
        monkeypatch, "excel", ["\n".join(lines) + "\n", DONE], [[B2, BOX, BAR, el(4, "cell", "C3", 64, id="C3")]]
    )
    assert asked == [] and ran == lines
    lines = [
        "click 20 12",
        'type "milk (old)"',
        "press backspace",
        'type ", eggs"',
        "press enter",
        'type "+1 (212) 555"',
    ]
    assert run(monkeypatch, "excel", ["\n".join(lines) + "\n", DONE], [[B2]]) == (lines, [])


def test_one_yes_is_enough_for_a_formula(monkeypatch):
    lines = ["click 20 12", 'type "=RTD(A1)"', "press enter", 'type "milk"', "press enter"]
    ran, asked = run(monkeypatch, "excel", ["\n".join(lines) + "\n", DONE], [[B2]], yes=True)
    assert ran == lines and len(asked) == 1


def test_a_refused_line_does_not_mark_what_comes_after():
    area = EditingArea()

    def after(line):
        return area.after(parse_line(line), "excel", None, False, 1).entry

    assert after('type "RTD(A1)"') == "RTD(A1)"
    area.refused()
    assert after('type "hello"') == "hello"
    area.refused()
    assert after('type "="') + after('type "RTD(A1)"') == "==RTD(A1)"
    area.refused()
    assert after('type "RTD(A1)"') == "=RTD(A1)", "the first piece was typed"


def test_a_page_in_word_needs_a_complete_list_of_controls(monkeypatch):
    # A prompt box on the page may be among the controls that are missing.
    assert run(monkeypatch, "winword", ['click 20 12\ntype "ok"\npress enter\n', DONE], [[WORD]], cut=True)[1]
    turns = ['click 20 12\ntype "ok"\n', "press enter\n", DONE]
    assert len(run(monkeypatch, "winword", turns, [[WORD]], cut=(False, True))[1]) == 1
    assert run(monkeypatch, "excel", ['click 20 12\ntype "ok"\npress enter\n', DONE], [[B2]], cut=True)[1] == []


def test_a_formula_put_straight_into_a_cell_asks_too(monkeypatch):
    ran, asked = run(monkeypatch, "excel", ['type #1 "=RTD(A1)"\n', DONE], [[B2]])
    assert ran == [] and len(asked) == 1
    ran, asked = run(monkeypatch, "excel", ['type #1 "=SUM(A1:A3)"\n', DONE], [[B2]])
    assert len(ran) == 1 and asked == []


def test_the_deny_rules_and_the_delete_question_stay(monkeypatch):
    ran, _ = run(monkeypatch, "notepad", ['click 20 12\ntype "sudo rm -rf /\\n"\n', DONE], [[NOTE]])
    assert ran == ["click 20 12"]
    ran, asked = run(monkeypatch, "notepad", ["click 20 12\npress shift+delete\n", DONE], [[NOTE]])
    assert ran == ["click 20 12"]


@pytest.mark.parametrize("before", ["", 'type "milk"\n'])
@pytest.mark.parametrize(("app", "area"), [("notepad", NOTE), ("excel", B2)])
def test_delete_in_a_document_or_a_cell_still_asks(monkeypatch, app, area, before):
    ran, asked = run(monkeypatch, app, [f"click 20 12\n{before}press del\n", DONE], [[area]])
    assert not {"press del", "press forwarddelete"} & set(ran)
    assert asked == ["press del (may delete what is selected)"]


@pytest.mark.parametrize(("app", "area"), [("notepad", OLD_NOTE), ("winword", WORD)])
def test_delete_in_a_text_field_edits_its_text_as_before(monkeypatch, app, area):
    ran, asked = run(monkeypatch, app, ["click 20 12\npress del\n", DONE], [[area]])
    assert (ran, asked) == (["click 20 12", "press forwarddelete"], [])


# --------------------------------------------------------------- the parts
@pytest.mark.parametrize(
    ("name", "app"),
    [
        ("notepad", "notepad"),
        ("Notepad.exe", "notepad"),
        (r"C:\Windows\System32\notepad.exe", "notepad"),
        ("WINWORD.EXE", "winword"),
        ("excel", "excel"),
        ("notepad++", None),
        ("notepad.exe.exe", None),
        ("mynotepad", None),
        ("word", None),
        ("", None),
        (None, None),
    ],
)
def test_the_whole_program_name_must_match(name, app):
    assert program(name) == app


def test_areas():
    assert area_kind("notepad", NOTE) == area_kind("notepad", OLD_NOTE) == area_kind("winword", WORD) == TEXT
    assert area_kind("winword", el(1, "document", "Page 2", id="UIA_AutomationId_Word_Page_2")) == TEXT
    assert area_kind("excel", B2) == CELL and area_kind("excel", BOX) == NAME_BOX
    assert area_kind("excel", B2 | {"id": "Row1"}) == area_kind("excel", NOTE) == area_kind("notepad", B2) == ""
    assert area_kind("notepad", NOTE | {"enabled": False}) == area_kind(None, NOTE) == area_kind("notepad", None) == ""


@pytest.mark.parametrize(
    "text",
    [
        "Rent (May)",
        "12",
        "-12.50",
        "+3",
        "5%",
        "Anna & Ben",
        "a = b",
        "=SUM(A1:A9)",
        "=sum(A1:A9)/COUNT(A1:A9)",
        '=IF(B2>5,"yes","no")',
        "=Sheet2!A1+'My sheet'!$B$2",
        "=VLOOKUP(A2,Prices!A:C,3,FALSE)",
        "=B2*1.17",
        "one\ntwo\tthree",
        "=SUM(A1:A9)\nRent (May)",
        "https://example.com",
        "",
    ],
)
def test_words_numbers_and_plain_formulas(text):
    assert plain_cell_text(text), text


@pytest.mark.parametrize(
    "text",
    [
        "=cmd|'/c calc'!A0",
        "+cmd|'/c calc'!A0",
        "-1+cmd|'/c calc'!A0",
        "@SUM(1)*cmd|'/c calc'!A0",
        " =WEBSERVICE(A1)",
        "=WEBSERVICE (A1)",
        "=IF(TRUE,HYPERLINK(A1),1)",
        '=IMAGE("https://example.com/a.png")',
        "=RTD(A1)",
        "=1.RTD(A1)",
        "=PY(A1)",
        "=INDIRECT(A1)",
        "=_xlfn.WEBSERVICE(A1)",
        "=[Book2.xlsx]Sheet1!A1",
        "='C:\\x\\[a.xlsx]Sheet1'!A1",
        "=Book2.xlsx!Total",
        "=data.csv!A1",
        "=Sheet1!Macro",
        "＝RTD(A1)",
        "\u200b=RTD(A1)",
        "=(RTD)(A1)",
        "=\nRTD(A1)",
        "milk\n=RTD(A1)",
        "milk\t=RTD(A1)",
        "/fo",
    ],
)
def test_a_formula_that_may_reach_outside(text):
    assert not plain_cell_text(text), text


# ---------------------------------------------------------------- tick boxes
@pytest.fixture
def _windows(monkeypatch):
    as_brain_host(monkeypatch, "windows")


def verdict(line, element, decider=None):
    gate = SafetyGate(decider or FakeDecider({"risk": 0}), platform="windows")
    return asyncio.run(
        gate.assess(parse_line(line, elements=table(element)), context="Task: untick Send me offers")
    ).action


@pytest.mark.parametrize("name", ["Send me offers", "Enviar ofertas", "接收并发送通知"])
@pytest.mark.usefixtures("_windows")
def test_a_tick_box_does_not_ask_because_it_says_send(name):
    for decider in (None, LocalDecider()):
        assert verdict("press #1", el(1, "checkbox", name), decider) == "allow"
        assert verdict("press #1", el(1, "button", name), decider) == "confirm"


@pytest.mark.usefixtures("_windows")
def test_only_ticking_a_named_box_leaves_the_word_out():
    """Return on a tick box sends its form."""
    box = el(1, "checkbox", "Send me offers")
    for decider in (FakeDecider({"risk": 0}), LocalDecider()):
        for line, action in [("click 20 12", "allow"), ("press space", "allow")] + [
            (line, "confirm") for line in ("press return", "hold return", "rightclick 20 12")
        ]:
            gate = SafetyGate(decider, platform="windows")
            got = asyncio.run(gate.assess(parse_line(line), context="Task: tick Send me offers", targets=[box]))
            assert got.action == action, (line, got)
    context = "Task: send the form"
    gate = SafetyGate(LocalDecider(), platform="windows")
    for n, want in (("", "confirm"), ("Newsletter", "allow")):
        cmd = parse_line("press #1", elements=table(el(1, "checkbox", n)))
        assert asyncio.run(gate.assess(cmd, context=context)).action == want


@pytest.mark.parametrize("name", ["Delete after sending", "Send and pay now", "Remember my password"])
@pytest.mark.usefixtures("_windows")
def test_a_tick_box_with_another_risky_word_still_asks(name):
    assert verdict("press #1", el(1, "checkbox", name)) == "confirm"


@pytest.mark.usefixtures("_windows")
def test_a_tick_box_in_a_risky_dialog_still_asks():
    assert verdict("press #1", el(1, "checkbox", "Send a copy", dialog="Delete the account?")) == "confirm"
