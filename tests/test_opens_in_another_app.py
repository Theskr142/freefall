"""With one app shared, the pictures show that app and nothing else. A PDF pressed in a file window, a mail's attachment
or a link opens in another program, and the picture stays the same. The model used to be told that its press did not
take effect, and opened the file again and again.
"""

import asyncio

import pytest

from brain_host import as_brain_host
from freefall.brain.loop import ONE_APP
from test_server import client
from test_slow_app import PRESS, app, told

ALONE = "If opening it was the task"


@pytest.mark.parametrize("one_app", [True, False])
@pytest.mark.parametrize("line", [PRESS, "press return\n", PRESS + 'done "it is open"\n'])
def test_a_press_that_shows_nothing_may_have_opened_another_app(line, one_app):
    brain, provider, pressed = app([line, 'done "it is open"\n'], verify_done=False)
    brain.shows_one_app = lambda: one_app
    result = asyncio.run(brain.run("open May.pdf"))
    assert result.status == "done" and len(pressed) == 1
    assert (ONE_APP in told(provider, 1), ALONE in told(provider, 1)) == (one_app, one_app)
    assert "may only be slow" in told(provider, 1)


@pytest.mark.parametrize("one_app", [True, False])
def test_the_checker_is_told_what_the_picture_leaves_out(one_app):
    brain, _, _ = app(['done "it is open"\n'])
    brain.shows_one_app = lambda: one_app
    asked, decide = [], brain._decide

    async def ask(questions, text="", **kw):
        asked.append(text)
        return await decide(questions, text=text, **kw)

    brain._decide = ask
    asyncio.run(brain.run("open May.pdf"))
    assert [ONE_APP in t for t in asked if "it is open" in t] == [one_app]


@pytest.mark.parametrize("capture", ["app", "screen"])
def test_only_a_session_that_shares_one_app_says_so(monkeypatch, capture):
    as_brain_host(monkeypatch, "windows")

    async def run():
        async with client("background", platform="windows", target_app="FixtureApp", capture=capture) as (_, s):
            brain = s.brain(planning=True)
            assert brain.shows_one_app() == (capture == "app") == any(ONE_APP in h for h in brain.hints)

    asyncio.run(run())
