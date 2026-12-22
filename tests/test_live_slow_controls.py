"""Live finds a named control also in an app whose controls take seconds to
read. The clock of the loop is made up, so nothing here waits."""

import asyncio
import json
import selectors

import pytest

from freefall.config import Config
from freefall.live.resolve import Resolver
from freefall.server.session import Session

SEND = {"id": "7", "role": "button", "title": "Send", "x": 100, "y": 200, "w": 80, "h": 30}


class Clock(asyncio.SelectorEventLoop):
    """A loop that skips the time nothing happens in."""

    def __init__(self):
        self.skipped = 0.0
        selector = selectors.DefaultSelector()
        select = selector.select

        def skip(timeout=None):
            if timeout:
                self.skipped += timeout
            return select(0 if timeout is not None else None)

        selector.select = skip
        super().__init__(selector)

    def time(self):
        return super().time() + self.skipped


class SlowApp:
    """A client that answers a question for the controls after `read_s`."""

    def __init__(self, read_s):
        self.read_s, self.session, self.asked = read_s, None, 0

    async def send(self, raw):
        msg = json.loads(raw)
        if msg["type"] == "ax.query":
            self.asked += 1
            if self.read_s is not None:
                answer = {"elements": [SEND], "windows": [], "frame": None}
                asyncio.get_running_loop().call_later(
                    self.read_s, self.session.resolve, msg["data"]["query_id"], answer
                )


def run(read_s, go):
    async def main():
        app = SlowApp(read_s)
        app.session = Session(Config(provider="fake"), app)
        began = asyncio.get_running_loop().time()
        found = await go(app.session)
        return found, asyncio.get_running_loop().time() - began, app

    with asyncio.Runner(loop_factory=Clock) as runner:
        return runner.run(main())


def find(name):
    return lambda session: Resolver(session.ax_query, None, lambda: None).find(name)


@pytest.mark.parametrize("read_s", [0.05, 1.0, 2.1, 4.4, 8.8])
def test_a_named_control_is_found_as_soon_as_the_app_has_answered(read_s):
    found, took, app = run(read_s, find("Send"))
    assert found is not None and found.via == "ax" and app.asked == 1
    assert took == pytest.approx(read_s, abs=0.5)


def test_a_client_that_never_answers_is_asked_once_and_ends_with_nothing():
    found, took, app = run(None, find("Send"))
    assert found is None and app.asked == 1 and took < 11
    assert not app.session.pending


def test_a_stop_ends_the_wait_at_once():
    async def stopped(session):
        question = asyncio.create_task(session.ax_query())
        await asyncio.sleep(0.5)
        question.cancel()
        await asyncio.gather(question, return_exceptions=True)
        return question.cancelled()

    cancelled, took, app = run(None, stopped)
    assert cancelled and took < 1 and not app.session.pending
