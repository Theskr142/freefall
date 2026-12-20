"""Live's draw tool should look up places, never text or drawing ids."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, call

import pytest

from freefall.commands import Command, parse_line
from freefall.live import Found, LiveAgent
from freefall.types import Frame


def drawing_agent():
    frame = Frame(b"", 400, 300, 0)
    session = SimpleNamespace(
        ring=SimpleNamespace(newest=lambda: frame),
        live_act=AsyncMock(side_effect=lambda lines: [f"{line} (ok)" for line in lines]),
    )
    found = Found(30, 40, "Alpha", "ax", 0)
    agent = LiveAgent(session, None, SimpleNamespace(find=AsyncMock(return_value=found)), None)
    agent.refs["t1"] = Found(70, 80, "Beta", "ax", 0)
    return agent


@pytest.mark.parametrize(
    "line",
    [
        "answer \"Write @'Alpha' to proceed\"",
        """answer 'Write @"Alpha", @t1 or @t99' """,
        r'card 5 6 "Use \"quotes\" around @t1" @t1',
        r"""label 5 6 'It\'s @t1 and @"Alpha"' """,
        "answer Tell @t1 to check",
        "answer @t1 wrote the note",
        "answer: @'Alpha' is a literal example",
        "circle 10 20 8 @t1",
        "box 10 20 4 5 @t99-backup",
        "erase @t1",
        "ink eraser @t99",
        "polyline 1 2 3 4 @t1",
    ],
)
def test_live_draw_preserves_text_and_ids(line):
    expected = parse_line(line, width=400, height=300)
    assert isinstance(expected, Command)
    a = drawing_agent()
    result = asyncio.run(a.tool_draw([line]))
    a.resolver.find.assert_not_awaited()
    assert result["ok"] and list(a.refs) == ["t1"]
    a.s.live_act.assert_awaited_once_with([expected.raw])


@pytest.mark.parametrize(
    ("line", "expected", "lookups"),
    [
        ('circle @"Alpha" 5 @t1', "circle 30 40 5 @t1", ["Alpha"]),
        ('ink badge 2 @t1 "Meet @t2"', 'step 2 70 80 "Meet @t2"', []),
        ('callout @"Alpha" "See @t1" @t2', 'card 30 40 "See @t1" @t2', ["Alpha"]),
        ('answer: @t1 "Read @t2"', 'answer 70 80 "Read @t2"', []),
        ('ink answer : @"Alpha" "Use @t1"', 'answer 30 40 "Use @t1"', ["Alpha"]),
        ('label @t1"See @t9"', 'label 70 80 "See @t9"', []),
        ('answer @t1 "See @t2"', 'answer 70 80 "See @t2"', []),
        ("answer @t1 “See @t2”", 'answer 70 80 "See @t2"', []),
        ('answer @"Alpha" "See @t1"', 'answer 30 40 "See @t1"', ["Alpha"]),
        ('1. ink arrow @t1, @"Alpha" "See @t9" @t1', 'arrow 70 80 30 40 "See @t9" @t1', ["Alpha"]),
        ("line(7, 8, @t1)", "line 7 8 70 80", []),
        ("circle @'John’s files' 5", "circle 30 40 5", ["John’s files"]),
        ('circle(@"Alpha", 7)', "circle 30 40 7", ["Alpha"]),
        ("`line 4 5 @t1`", "line 4 5 70 80", []),
        ("rectangle @t1 10 10", "box 70 80 10 10", []),
        (r'circle @"Say \"yes\"" 5', "circle 30 40 5", ['Say "yes"']),
        ('stroke @"Alpha" @t1 90 100 @t8', "stroke 30 40 70 80 90 100 @t8", ["Alpha"]),
        ('stroke 1 2 3 4 @"Alpha"', "stroke 1 2 3 4 30 40", ["Alpha"]),
        ("erase @t1 10 10", "erase 70 80 10 10", []),
    ],
)
def test_live_draw_resolves_only_points(line, expected, lookups):
    a = drawing_agent()
    assert asyncio.run(a.tool_draw(line))["ok"]
    assert a.resolver.find.await_args_list == [call(t) for t in lookups]
    a.s.live_act.assert_awaited_once_with([expected])


@pytest.mark.parametrize(
    "line",
    [
        'click @"Alpha"',
        'ink click @"Alpha"',
        'nonsense @"Alpha"',
        'clear @"Alpha"',
        'label 1 2 "bad @t1',
        "circle @t99 2",
        "arrow 1 2 @t99",
        'step 1 @t99 "Missing"',
        'answer @t99 "Missing"',
        'answer: @t99 "Missing"',
        "- - circle 1 2 3 @t9",
        'circle @"Open 4',
        'label @t1 "cut',
        'card 3 4 "incomplete @\\"Alpha\\"',
    ],
)
def test_live_draw_rejects_invalid_batch_without_dispatch(line):
    a = drawing_agent()
    assert not asyncio.run(a.tool_draw(["clear", line]))["ok"]
    a.resolver.find.assert_not_awaited()
    a.s.live_act.assert_not_awaited()


def test_live_draw_keeps_validation_and_ref_order():
    a = drawing_agent()
    result = asyncio.run(a.tool_draw(['circle @"Alpha" 6', "arrow @t2 @t1"]))
    assert result["ok"]
    a.resolver.find.assert_awaited_once_with("Alpha")
    a.s.live_act.assert_awaited_once_with(["circle 30 40 6", "arrow 30 40 70 80"])
    a.s.live_act.reset_mock()
    assert not asyncio.run(a.tool_draw("box @t2 500 10"))["ok"]
    a.s.live_act.assert_not_awaited()
