"""The planner is told the date and time on the user's PC on every turn, so
"fill in today's date" or "book it for next Friday" is not a guess. In
Background the picture shows one window and no clock. No model, no real input."""

import asyncio
import locale
from datetime import datetime

import pytest

from freefall.brain import prompt
from freefall.brain.prompt import build_context, system_prompt
from freefall.types import Frame

from test_brain import make


def context(**kw):
    frame = Frame(b"\xff\xd8jpeg", 1280, 800, 0.0)
    return build_context(
        task="fill in today's date",
        frame=frame,
        turn=1,
        max_turns=3,
        held="none",
        confirmed=[],
        feedback=[],
        **kw,
    )


@pytest.mark.parametrize(
    "now, line",
    [
        (datetime(2026, 12, 22, 1, 39), "Now: Tuesday 2026-12-22 01:39, the user's local time"),
        (datetime(2027, 1, 3, 23, 5, 59), "Now: Sunday 2027-01-03 23:05, the user's local time"),
        (datetime(2028, 2, 29, 0, 0), "Now: Tuesday 2028-02-29 00:00, the user's local time"),
    ],
)
@pytest.mark.parametrize("guide", [False, True])
def test_the_date_follows_the_task(monkeypatch, now, line, guide):
    monkeypatch.setattr(prompt, "local_now", lambda: now, raising=False)
    lines = context(guide=guide).splitlines()
    assert lines[0].endswith("fill in today's date") and lines[1] == line


def test_the_day_is_in_english_whatever_the_language_of_the_pc(monkeypatch):
    before = locale.setlocale(locale.LC_TIME)
    for name in ("de_DE.UTF-8", "de-DE", "German_Germany.1252"):
        try:
            locale.setlocale(locale.LC_TIME, name)
            break
        except locale.Error:
            continue
    else:
        pytest.skip("no German locale on this machine")
    try:
        monkeypatch.setattr(prompt, "local_now", lambda: datetime(2026, 12, 22, 1, 39), raising=False)
        assert "Now: Tuesday 2026-12-22 01:39," in context()
    finally:
        locale.setlocale(locale.LC_TIME, before)


def test_every_turn_gets_the_time_of_that_turn(monkeypatch):
    minutes = iter(range(60))
    monkeypatch.setattr(prompt, "local_now", lambda: datetime(2026, 12, 22, 1, next(minutes)), raising=False)
    brain, provider, _, _ = make(["wait 50\n", 'done "ok"\n'])
    asyncio.run(brain.run("fill in today's date"))
    seen = [call["messages"][-1].content.splitlines()[1] for call in provider.calls]
    assert len(seen) == 2 and seen[0] != seen[1]
    assert all(line.startswith("Now: Tuesday 2026-12-22 01:") for line in seen)


def test_the_part_that_is_cached_has_no_date(monkeypatch):
    before = system_prompt()
    monkeypatch.setattr(prompt, "local_now", lambda: datetime(2031, 5, 6, 7, 8), raising=False)
    assert system_prompt() == before and "Now:" not in before
