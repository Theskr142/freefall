"""The repeat guard and a retype that changes the screen (#1260, item 4).

A field that appends shows new text after every identical `type`, so a
changed screen is no sign of progress for a turn that types: the same typing
turn three times running stops as stuck. Scrolls and Next clicks that keep
changing the screen stay exempt. `type #N` counts as the same by the field N
stood for, not by its number, which belongs to one element table only.
"""

import asyncio
from io import BytesIO

import pytest
from PIL import Image

from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.elements import parse_table
from freefall.providers.fake import FakeProvider
from freefall.server.session import HEADER, Session

from brain_host import as_brain_host
from test_brain import _clicks, _live, _screen_moves_after_each_action

# The local decider's step_done has no opinion: a fixed 0.5.
NO_OPINION = FakeDecider({"risk": 0})


def _typed(backend):
    return [e.text for e in backend.posted if e.kind == "unicode"]


@pytest.mark.parametrize("line", ['type "hello"', 'write "hello"'])
def test_retyping_into_a_field_that_appends_stops_as_stuck(line):
    brain, provider, backend, _ = _live(line + "\n", decider=NO_OPINION, max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3 and len(provider.calls) == 3
    assert _typed(backend) == ["hello", "hello"]  # the third copy never ran
    assert "exactly the same actions" in provider.calls[2]["messages"][1].content


def test_a_typing_turn_with_other_lines_is_still_a_typing_turn():
    brain, provider, backend, _ = _live('click 400 300\ntype "hello"\n', decider=NO_OPINION, max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["hello", "hello"]


def test_retyping_with_no_screen_change_is_stuck_as_before():
    brain, provider, backend, _ = _live('type "hello"\n', decider=NO_OPINION, max_turns=6)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["hello", "hello"]


def test_a_focus_click_before_new_text_still_runs_after_two_retypes():
    # The third turn starts like the last two, then types something else: the
    # click that focuses its field must not be skipped as a third copy.
    pair = 'click 400 300\ntype "one"\n'
    brain, _, backend, _ = _live([pair, pair, 'click 400 300\ntype "two"\n'], decider=NO_OPINION, max_turns=3)
    _screen_moves_after_each_action(brain)
    asyncio.run(brain.run("fill the form"))
    assert _typed(backend) == ["one", "one", "two"] and _clicks(backend) == 3


def test_a_key_after_a_skipped_retype_is_skipped_too():
    brain, _, backend, _ = _live('type "hello"\npress return\n', decider=NO_OPINION, max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("send hello"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["hello", "hello"]
    assert sum(e.kind == "key_down" for e in backend.posted) == 2


@pytest.mark.parametrize(
    "turn",
    [
        'type "0"\npress tab\n',
        'press tab\ntype "0"\n',
        'type "0\\t"\n',
        'type "0"\npress down\n',
        'click 400 300\ntype "none"\nclick 900 700\n',
    ],
    ids=["then Tab", "Tab first", "Tab in the text", "then Down", "then Next"],
)
def test_a_typing_turn_that_moves_on_by_itself_keeps_running(turn):
    # "Put 0 in these ten cells", "write none on every page": each copy
    # types into another field.
    brain, provider, backend, _ = _live(turn, decider=NO_OPINION, max_turns=5)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("fill them all"))
    assert result.status == "max_turns" and len(provider.calls) == 5
    assert len(_typed(backend)) == 5


def test_a_typing_turn_that_moves_on_still_stops_when_nothing_changes():
    brain, _, backend, _ = _live('type "0"\npress tab\n', decider=NO_OPINION, max_turns=6)
    result = asyncio.run(brain.run("fill them all"))
    assert result.status == "stuck" and result.turns == 3
    assert _typed(backend) == ["0", "0"]


@pytest.mark.parametrize("line", ["scroll 640 400 0 500", "click 900 700"])
def test_scrolls_and_next_clicks_that_change_the_screen_keep_running(line):
    brain, provider, backend, _ = _live(line + "\n", decider=NO_OPINION, max_turns=5)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "max_turns" and result.turns == 5 and len(provider.calls) == 5
    assert _typed(backend) == []
    if line.startswith("click"):
        assert _clicks(backend) == 5


class ReadsTheScreen(FakeDecider):
    """step_done says done once a frame shows the typed text."""

    async def decide(self, questions, *, text="", images=(), state=None):
        shown = any(f.jpeg.startswith(b"\xff\xd8moved") for f in images)
        self.answers = {"risk": 0, "step_done": 0.95 if shown else 0.1}
        return await super().decide(questions, text=text, images=images, state=state)


def test_a_decider_that_reads_the_screen_ends_the_run_after_one_type():
    brain, provider, backend, _ = _live('type "hello"\n', decider=ReadsTheScreen(), max_turns=6)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("write hello in the note"))
    assert result.status == "done" and result.turns == 1
    assert _typed(backend) == ["hello"]
    assert "verified complete by step_done" in result.summary


# ---------------------------------------- type #N across element tables
def _field(n, title="Search", y=60, **more):
    return {"n": n, "role": "field", "title": title, "x": 20, "y": y, "w": 280, "h": 20, **more}


def _background(monkeypatch, tables, script):
    """A Windows Background session with a scripted client: after each command
    it sends a changed screen, and after a typing one the next element table.
    Returns the result and each command sent, with the table it named."""
    as_brain_host(monkeypatch, "windows")
    s = Session(Config(provider="fake", decider="fake", max_turns=len(tables), app_response_timeout_s=0.01))
    s.local, s.platform, s.target_app = False, "windows", "Browser"
    s.mode, s.consent, s.modes = "background", True, {"dry-run", "background"}
    sent = []

    def show():
        seq, i = len(sent) + 1, sum(line.startswith("type") for line, _ in sent)
        if i == len(tables):
            return
        jpeg = BytesIO()
        Image.new("RGB", (320, 200), (20 * seq, 0, 0)).save(jpeg, "JPEG")
        s.media(HEADER.pack(1, float(seq), seq) + jpeg.getvalue())
        table = {"table": f"t{i}", "frame_seq": seq, "frame": [320, 200], "elements": tables[i]}
        s.elements.put(parse_table(table))

    async def emit(kind, **data):
        pass

    async def request(key, kind, timeout, *, cmds):
        sent.append((cmds[0]["line"], (cmds[0].get("element") or {}).get("table")))
        show()
        return {"ok": True}

    async def go():
        s.emit, s.request = emit, request
        show()
        try:
            brain = s.brain(model=FakeProvider(script=script))
            return await brain.run("fill it in")
        finally:
            await s.close()

    return asyncio.run(go()), sent


def test_the_same_field_renumbered_and_filling_up_stops_as_stuck(monkeypatch):
    tables = [[_field(27 + i, value="sample" * i or None)] for i in range(6)]
    result, sent = _background(monkeypatch, tables, [f'type #{27 + i} "sample"\n' for i in range(6)])
    assert result.status == "stuck" and result.turns == 3
    assert sent == [('type #27 "sample"', "t0"), ('type #28 "sample"', "t1")]


@pytest.mark.parametrize(
    "fields",
    [
        [("Street", 30), ("City", 80), ("Country", 130)],
        [("Amount", 30), ("Amount", 80), ("Amount", 130)],  # one name, three places
        [("Street", 80), ("City", 80), ("Country", 80)],  # one place, three names
    ],
)
def test_different_fields_with_the_same_number_are_all_filled(monkeypatch, fields):
    tables = [[_field(27, title, y)] for title, y in fields]
    result, sent = _background(monkeypatch, tables, 'type #27 "sample"\n')
    assert result.status == "max_turns"
    assert sent == [('type #27 "sample"', f"t{i}") for i in range(3)]


@pytest.mark.parametrize("verb,role", [("focus", "field"), ("press", "button")])
def test_a_line_that_picks_the_field_counts_by_that_field_too(monkeypatch, verb, role):
    turn = f'{verb} #27\ntype "none"\n'
    # Another field under the same number each turn: all are filled.
    others = [[_field(27, title, y, role=role)] for title, y in [("Street", 30), ("City", 80), ("Zip", 130)]]
    result, sent = _background(monkeypatch, others, turn)
    assert result.status == "max_turns"
    assert [line for line, _ in sent] == [f"{verb} #27", 'type "none"'] * 3
    # The same field under another number each turn: the third copy stops.
    same = [[_field(27 + i, "City", 30, role=role)] for i in range(4)]
    result, sent = _background(monkeypatch, same, [turn.replace("27", str(27 + i)) for i in range(4)])
    assert result.status == "stuck" and result.turns == 3
    assert [line for line, _ in sent].count('type "none"') == 2


def test_other_text_in_the_same_field_is_not_a_repeat(monkeypatch):
    texts = ["one", "one", "two"]
    result, sent = _background(monkeypatch, [[_field(27)]] * 3, [f'type #27 "{t}"\n' for t in texts])
    assert result.status == "max_turns" and [line for line, _ in sent] == [f'type #27 "{t}"' for t in texts]
