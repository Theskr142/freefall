"""Continuous voice: a line that moved keyboard focus in one request still
counts when the next request starts right after it (public #1458, #338).

Each request gets its own brain. The wait before focus is read again
(FOCUS_REPORT_LAG_S) starts at the last line that may have moved it, whichever
request that line was in. Offline: a fake user32, a dry run, nothing is posted.
"""

import asyncio
from types import SimpleNamespace

import pytest

from freefall import cli, providers
from freefall.act import win_keyboard_focus
from freefall.audio import session
from freefall.brain import Brain
from freefall.capture import backends, displays
from freefall.capture.capturer import Capturer
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.types import DisplayGeometry, Frame

from brain_host import as_brain_host
from test_win_cli_keyboard_focus import FakeUser32

CLICK = 'click 10 10\ndone "ok"\n'
SPEAK = 'say "hello"\ndone "ok"\n'
TYPE = 'type "one two"\ndone "ok"\n'


@pytest.mark.parametrize(
    "replies, verdict",
    [([CLICK, TYPE], "confirm"), ([CLICK, SPEAK, TYPE], "confirm"), ([SPEAK, TYPE], "allow")],
    ids=["a click just before", "a click two requests before", "no line moved focus"],
)
def test_the_focus_wait_holds_across_requests(monkeypatch, tmp_path, replies, verdict):
    as_brain_host(monkeypatch, "windows")
    reader = win_keyboard_focus.focused_brain
    monkeypatch.setattr(win_keyboard_focus, "focused_brain", lambda base: reader(base, platform="win32"))
    monkeypatch.setattr(win_keyboard_focus, "_api", FakeUser32())
    # So a slow runner cannot wait it out.
    monkeypatch.setattr(win_keyboard_focus, "FOCUS_REPORT_LAG_S", 30.0)

    brains = []
    original = Brain.run

    async def record(brain, task):
        brains.append(brain)
        return await original(brain, task)

    async def queue(args, cfg, decider, switch, run_request, out, **kwargs):
        for n in range(len(replies)):
            assert await run_request(f"request {n + 1}")
        return 0

    def capture(c):
        c.ring.push(Frame(b"\xff\xd8jpeg", 640, 480, c.clock.now(), display=c.display))
        return c

    monkeypatch.setattr(Brain, "run", record)
    monkeypatch.setattr(session, "run_continuous", queue)
    monkeypatch.setattr(providers, "get_provider", lambda *_: FakeProvider(script=list(replies)))
    monkeypatch.setattr(displays, "pick_display", lambda _: DisplayGeometry(1, 0, 0, 640, 480, 1, True))
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="fake"))
    monkeypatch.setattr(Capturer, "start", capture)
    args = cli.build_parser().parse_args(["run", "--voice-file", "fixture.wav", "--continuous", "--no-tap"])
    cfg = Config(provider="fake:demo", decider="local", data_dir=str(tmp_path), runs_dir=str(tmp_path))
    assert asyncio.run(cli._run_async(args, cfg)) == 0

    assert len(set(map(id, brains))) == len(replies), "each request has its own brain"
    typed = [t for t in brains[-1].timings if t.command.startswith("type")]
    assert [t.extra["verdict"] for t in typed] == [verdict]
