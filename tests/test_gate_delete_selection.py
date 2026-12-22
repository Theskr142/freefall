"""Delete off macOS removes the selected files or messages (File Explorer,
Outlook), and so does Ctrl+D on Windows. Nothing on the line says what is
selected, so it asks unless a text field is known to have keyboard focus.

Fake planner, decider and client: no real app, key or file.
"""

import asyncio
import json

import pytest

from freefall.commands import parse_line
from freefall.decide.fake import FakeDecider
from freefall.providers.fake import FakeProvider
from freefall.safety.gate import SafetyGate

from brain_host import as_brain_host
from test_brain import make
from test_gate_focus_holds import LOW, client, el, payload, replay, send

FIELD = el(1, "field", "Search", 2, 2, w=80)
FILE = el(2, "listitem", "report.txt", 2, 40, w=80)
BUTTON = el(3, "button", "Refresh", 2, 70)
REASON = "may delete what is selected"
TASK = "Tidy up my Downloads folder."


def run(monkeypatch, script, platform="windows", elements=(FIELD, FILE, BUTTON), **kw):
    """(lines the client ran before `done`, questions asked); every question is refused."""
    ran, asked, _ = asyncio.run(replay(monkeypatch, elements, script, TASK, platform=platform, **kw))
    return [line for line in ran if not line.startswith("done")], asked


def run_yes(monkeypatch, script, elements, refuse=REASON):
    """(lines the client ran, the lines that asked for this reason): only those are refused."""
    monkeypatch.setenv("FREEFALL_FAKE_ANSWERS", json.dumps({"risk": LOW, "step_done": 1.0}))
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: FakeProvider(script=[script]))
    as_brain_host(monkeypatch, "windows")
    ran, asked = [], []

    async def go():
        async with client(decider="fake", platform="windows") as (ws, _):
            await send(ws, "ax.elements", **payload(*elements))
            await asyncio.sleep(0.05)
            await send(ws, "input.text.append", text=TASK)
            async with asyncio.timeout(10):
                while True:
                    event = json.loads(await ws.recv())
                    kind, data = event["type"], event["data"]
                    if kind == "computer.commands":
                        for c in data["cmds"]:
                            ran.append(c["line"])
                            await send(
                                ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)]
                            )
                    elif kind == "confirm.request":
                        refused = refuse in json.dumps(data)
                        if refused:
                            asked.append(data["summary"])
                        await send(ws, "confirm.reply", confirm_id=data["confirm_id"], approved=not refused)
                    elif kind == "task.updated" and data["state"] in ("done", "stopped", "failed"):
                        return

    asyncio.run(go())
    return [line for line in ran if not line.startswith("done")], asked


@pytest.mark.parametrize("elements", [(FIELD, FILE, BUTTON), ()], ids=["controls known", "controls unknown"])
@pytest.mark.parametrize(
    "platform, line",
    [
        ("windows", "press del"),
        ("windows", "press delete"),
        ("windows", "press ctrl+del"),
        ("windows", "hold del"),
        ("windows", "press ctrl+d"),
        ("linux", "press del"),
    ],
)
def test_deleting_the_selection_asks(monkeypatch, platform, line, elements):
    ran, asked = run(monkeypatch, f'press ctrl+a\n{line}\ndone "ok"\n', platform, elements)
    assert ran == ["press ctrl+a"] and len(asked) == 1


def test_a_typed_d_under_a_held_ctrl_asks_like_ctrl_d(monkeypatch):
    ran, asked = run(monkeypatch, 'hold ctrl\ntype "d"\ndone "ok"\n')
    assert "type" not in " ".join(ran) and len(asked) == 1


@pytest.mark.parametrize("move", ["click 10 45", "press tab", "press #3", "click 60 60"])
def test_a_field_used_earlier_does_not_count_after_focus_moves(monkeypatch, move):
    ran, asked = run(monkeypatch, f'click 10 5\n{move}\npress del\ndone "ok"\n')
    assert len(ran) == 2 and len(asked) == 1


@pytest.mark.parametrize("line", ["press del", "press ctrl+a\npress del", "press del\npress del\npress del"])
@pytest.mark.parametrize("focus", ["click 10 5", "focus #1", "press #1"])
@pytest.mark.parametrize("platform", ["windows", "linux"])
def test_editing_a_known_text_field_does_not_ask(monkeypatch, platform, focus, line):
    ran, asked = run(monkeypatch, f'{focus}\n{line}\ndone "ok"\n', platform)
    assert asked == [] and len(ran) == 1 + len(line.splitlines())


# File Explorer as its accessibility tree gives it: each file is a row, and its
# name and type are text fields inside the row.
EXPLORER = (
    el(1, "field", "Address Bar", 2, 2, w=60),
    el(2, "field", "Search box", 80, 2, w=40),
    el(3, "row", "one.txt", 2, 24, w=120, h=12),
    el(4, "field", "Name", 8, 26, w=48, h=8),
    el(5, "field", "Type", 86, 26, w=24, h=8),
    el(6, "row", "two.txt", 2, 36, w=120, h=12),
    el(7, "field", "Name", 8, 38, w=48, h=8),
)


@pytest.mark.parametrize("select", ["click 20 30", "click 90 30", "press #4", "focus #4", "press #3", "click 4 30"])
@pytest.mark.parametrize("line", ["press del", "press ctrl+a\npress del", "press ctrl+d"])
def test_a_file_name_in_a_list_is_not_a_text_field(monkeypatch, select, line):
    ran, asked = run(monkeypatch, f'{select}\n{line}\ndone "ok"\n', elements=EXPLORER)
    assert not {"press del", "press forwarddelete", "press ctrl+d"} & set(ran) and len(asked) == 1


@pytest.mark.parametrize("focus", ["click 90 5", "press #2", "click 20 30\nclick 90 5"])
def test_the_search_box_beside_the_list_is_a_text_field(monkeypatch, focus):
    ran, asked = run(monkeypatch, f'{focus}\npress ctrl+a\npress del\ndone "ok"\n', elements=EXPLORER)
    assert ran[-1] == "press forwarddelete" and asked == []


@pytest.mark.parametrize(
    "enter", ["press return", "press return\npress ctrl+a", 'type "\\n"', "press return\npress space"]
)
@pytest.mark.parametrize("line", ["press del", "press ctrl+d"])
def test_after_return_the_focus_may_be_on_a_file(monkeypatch, enter, line):
    # In Explorer, Return in the address bar or the search box moves to the first file.
    ran, asked = run_yes(monkeypatch, f'click 10 5\ntype "Old"\n{enter}\n{line}\ndone "ok"\n', EXPLORER)
    assert ran == ["click 10 5", 'type "Old"', *enter.splitlines()]
    assert asked == [f"{line} ({REASON})"]


def test_a_line_break_typed_by_number_counts_as_return(monkeypatch):
    ran, asked = run_yes(monkeypatch, 'type #1 "Old\\n"\npress del\ndone "ok"\n', EXPLORER)
    assert len(ran) == 1 and len(asked) == 1


@pytest.mark.parametrize("again", ["click 10 5", "click 90 5", "focus #2", 'type #1 "New"'])
def test_a_field_chosen_again_after_return_counts(monkeypatch, again):
    ran, asked = run_yes(monkeypatch, f'click 10 5\npress return\n{again}\npress del\ndone "ok"\n', EXPLORER)
    assert ran[-1] == "press forwarddelete" and asked == []


@pytest.mark.parametrize("key", ["enter", "space"])  # enter: the Return before it is written another way
@pytest.mark.parametrize(
    "before",
    [
        "click 10 5\npress return\npress ctrl+a",  # Return gave the focus to the page
        "click 20 30\npress backspace",  # a file's name: the question "Delete this file?" may be open
        "click 20 30\npress del",
    ],
)
def test_a_key_that_edits_elsewhere_leaves_the_focus_unknown(monkeypatch, before, key):
    script = f'{before}\npress {key}\ndone "ok"\n'
    ran, asked = run_yes(monkeypatch, script, EXPLORER, refuse=f"press {key}")
    assert ran == before.replace("press del", "press forwarddelete").splitlines() and len(asked) == 1


def test_a_reported_list_item_asks(monkeypatch):
    ran, asked = run(monkeypatch, 'press del\ndone "ok"\n', focus=dict(role="listitem", title="report.txt"))
    assert ran == [] and len(asked) == 1


def test_a_reported_text_field_does_not_ask(monkeypatch):
    ran, asked = run(monkeypatch, 'press del\ndone "ok"\n', focus=dict(role="field", title="Search"))
    assert len(ran) == 1 and asked == []


@pytest.mark.parametrize(
    "platform, line",
    [
        ("windows", "press backspace"),
        ("windows", "press ctrl+shift+d"),
        ("windows", "press d"),
        ("linux", "press ctrl+d"),  # a bookmark in the file managers there
        ("macos", "press del"),
        ("macos", "press ctrl+d"),
    ],
)
def test_other_keys_do_not_ask(monkeypatch, platform, line):
    ran, asked = run(monkeypatch, f'{line}\ndone "ok"\n', platform)
    assert len(ran) == 1 and asked == []


def test_the_reason_names_the_selection(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    brain, _, backend, _ = make("press del\n", platform="windows", dry_run=False, max_turns=1)
    seen = []

    async def confirm(cmd, verdict):
        seen.append((cmd.raw, verdict.reason))
        return False

    brain.gate.live, brain.gate.confirm = True, confirm
    asyncio.run(brain.run(TASK))
    assert seen == [("press del", REASON)] and backend.posted == []


def test_a_risky_score_still_asks_in_a_text_field(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    gate = SafetyGate(FakeDecider({"risk": 4}), platform="windows")
    assert asyncio.run(gate.assess(parse_line("press del"))).action == "confirm"
