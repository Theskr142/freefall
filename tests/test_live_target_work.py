"""Live lookups that need no label comparison or have no target at all."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from freefall.live import LiveAgent, Resolver
from freefall.live import resolve
from freefall.types import Frame


def test_current_main_tie_order_is_preserved():
    first = dict(role="AXButton", x=10, y=12, w=15, h=8, title="Back", tag="first")
    second = dict(first, x=40, title="Next", tag="second")
    field = dict(first, role="AXTextField", y=40, title="Name", tag="field")
    controls = [second, dict(first, w=0), field, first]

    # Pinned main chose the first equally positioned input when every other
    # tie-breaker was equal.
    assert resolve.match_ax("the first button", controls)[0] is first
    assert resolve.match_ax("second button", controls)[0] is second
    assert resolve.match_ax("field", controls)[0] is field
    assert resolve.match_ax("third button", controls) is None
    assert resolve.match_ax("button", controls, threshold=0.95) is None

    assert resolve.match_ax("Next button", controls)[0] is second


def test_layer_wins_a_score_tie_but_a_stronger_score_still_wins():
    background = dict(role="AXButton", x=3, y=10, w=10, h=8, title="Next", tag="background")
    overlay = dict(background, x=30, y=60, layer=1, tag="overlay")
    stronger_background = dict(background, title="Next home", tag="stronger")
    peer = dict(background, x=40, tag="peer")

    # Foreground layer is a tie-breaker only. A lower overlay therefore beats
    # a higher background, but any stronger score wins over both.
    assert resolve.match_ax("Next button", [background, overlay])[0] is overlay
    assert resolve.match_ax("Next home button", [overlay, stronger_background])[0] is stronger_background

    # With the same score, layer and height, the client's input order wins.
    assert resolve.match_ax("Next button", [background, peer])[0] is background


def test_role_only_and_zero_area_candidates_do_not_scan_labels(monkeypatch):
    first = dict(role="AXButton", x=10, y=12, w=15, h=8, title="Back")
    second = dict(first, x=40, title="Next")
    zero_area = dict(first, x=80, w=0, title="Next")
    controls = [second, zero_area, first]
    labels = Mock(wraps=resolve.candidate_text)
    monkeypatch.setattr(resolve, "candidate_text", labels)

    assert resolve.match_ax("the first button", controls)[0] is first
    assert resolve.match_ax("second button", controls)[0] is second
    assert resolve.match_ax("button", controls, threshold=0.95) is None
    labels.assert_not_called()

    # Finding a valid candidate still reads only its label, not the invalid
    # zero-area candidate's.
    assert resolve.match_ax("Next button", controls)[0] is second
    assert [args.args[0] for args in labels.call_args_list] == [second]


def test_perfect_match_skips_candidates_that_cannot_win_the_tie(monkeypatch):
    lower = dict(role="AXButton", x=3, y=60, w=10, h=8, title="Next")
    higher = dict(lower, x=30, y=10)
    peer = dict(higher, x=5)
    controls = [lower, dict(lower, y=70), dict(lower, y=0, w=0), higher, peer]
    labels = Mock(wraps=resolve.candidate_text)
    monkeypatch.setattr(resolve, "candidate_text", labels)

    chosen, score = resolve.match_ax("Next button", controls)
    assert chosen is higher and score == 1.0
    assert [args.args[0] for args in labels.call_args_list] == [lower, higher]
    # An ordinal still needs its peers, even at the same height.
    assert resolve.match_ax("first Next button", controls)[0] is peer
    assert resolve.match_ax("Next button", controls, threshold=1.1) is None


@pytest.mark.parametrize("y", [None, "5", [1]])
def test_an_unusual_height_after_a_perfect_match_is_handled_as_before(y):
    button = dict(role="AXButton", x=3, y=10, w=10, h=8, title="Next")
    text = dict(role="AXStaticText", x=3, w=10, h=8, title="Unrelated", y=y)
    assert resolve.match_ax("Next button", [button, text]) == (button, 1.0)


def test_an_unusual_height_below_the_threshold_returns_no_match():
    button = dict(role="AXButton", x=3, y=None, w=10, h=8, title="Next")
    assert resolve.match_ax("button", [button], threshold=1.1) is None


def test_a_partial_match_never_hides_a_stronger_one_lower_down():
    partial = dict(role="AXButton", x=0, y=3, w=5, h=6, title="Go")
    complete = dict(partial, y=20, title="Go back")
    assert resolve.match_ax("Go back button", [partial, complete]) == (complete, 1.0)
    assert resolve.match_ax("unmatched", [dict(partial, y=-1)], threshold=0) is None


@pytest.mark.parametrize("target", ["", "  ", "\t\u00a0\n"])
def test_blank_target_skips_queries_choices_and_vision(target):
    query = AsyncMock(return_value=[dict(role="AXButton", x=1, y=2, w=3, h=4)])
    chooser = SimpleNamespace(decide=AsyncMock(return_value=[]))
    frame = Mock(return_value=Frame(b"", 100, 100, 0))
    vision = SimpleNamespace(name="fake", locate=AsyncMock(return_value=(4, 5)))
    resolver = Resolver(query, vision, frame, chooser)

    assert asyncio.run(resolver.find(target, wait_s=0)) is None
    assert resolver.stats["miss"] == 1
    query.assert_not_awaited()
    chooser.decide.assert_not_awaited()
    frame.assert_not_called()
    vision.locate.assert_not_awaited()


def test_blank_reference_cannot_draw_or_turn_into_a_click():
    frame = Frame(b"", 100, 100, 0)
    vision = SimpleNamespace(name="fake", locate=AsyncMock(return_value=(4, 5)))
    session = SimpleNamespace(
        ring=SimpleNamespace(newest=lambda: frame),
        live_act=AsyncMock(),
        emit=AsyncMock(),
    )
    agent = LiveAgent(session, None, Resolver(None, vision, session.ring.newest), None)

    async def run():
        assert (await agent.tool_find(" "))["found"] is False
        line, error = await agent._resolve_line('click @"   "')
        assert line is None and error
        assert not (await agent.tool_draw('circle @"   " 8'))["ok"]

    asyncio.run(run())
    vision.locate.assert_not_awaited()
    session.emit.assert_not_awaited()
    session.live_act.assert_not_awaited()
    assert not agent.refs


@pytest.mark.parametrize("target", ["+", "保存", "the last one"])
def test_nonempty_target_can_fall_back_even_without_known_words(target):
    frame = Frame(b"", 100, 100, 0)
    query = AsyncMock(return_value=[])
    vision = SimpleNamespace(name="fake", locate=AsyncMock(return_value=(4, 5)))
    resolver = Resolver(query, vision, lambda: frame)

    found = asyncio.run(resolver.find(target, wait_s=0))
    assert (found.x, found.y) == (4, 5)
    query.assert_awaited_once()
    vision.locate.assert_awaited_once_with(target, frame)
