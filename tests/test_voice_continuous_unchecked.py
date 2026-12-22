"""Three spoken requests in one listening session, on a computer without an OpenAI key.

The offline checker cannot look at the screen, so no request is checked. That is no failure: the next one still runs,
and all are closed. Offline: made-up microphone, speech, model and screen, and the dry-run input backend.
"""

import asyncio
from contextlib import closing
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall import act, audio, cli, providers
from freefall.act import backend as act_backend
from freefall.act import focus
from freefall.brain import Brain
from freefall.capture import backends, displays
from freefall.capture.capturer import Capturer
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.tasks import TaskStore
from freefall.types import DisplayGeometry, Frame

WORDS = ["open calendar", "scroll down", "open mail"]


@pytest.mark.parametrize(
    "p, ended",
    [
        (None, ["done", "done", "done"]),  # the offline checker's own answer
        (0.9, ["done", "done", "done"]),
        (0.2, ["active"]),  # control: a checker that can see says no, and listening ends
    ],
)
def test_the_next_request_runs_when_nothing_could_check_the_last_one(monkeypatch, tmp_path, p, ended):
    dry = act_backend.make_input_backend(False)

    async def chunks(*_a, **_k):
        for _ in WORDS:
            yield b"\x40\x1f" * 1600, 16000
            yield bytes(16000), 16000
        await asyncio.sleep(3)  # the microphone stays open; its end ends the session

    def capture(c):
        c.ring.push(Frame(b"\xff\xd8jpeg", 640, 480, c.clock.now(), display=c.display))
        return c

    if p is not None:
        monkeypatch.setattr(Brain, "_verify_done", AsyncMock(return_value=p))
    monkeypatch.setattr(providers, "get_provider", lambda *_: FakeProvider(script=['done "ok"\n'] * 3))
    monkeypatch.setattr(displays, "pick_display", lambda _: DisplayGeometry(1, 0, 0, 640, 480, 1, True))
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="fake"))
    for module in (act, act_backend):
        monkeypatch.setattr(module, "make_input_backend", lambda live: dry, raising=False)
    monkeypatch.setattr(focus, "make_front_app", lambda: None)
    monkeypatch.setattr(Capturer, "start", capture)
    monkeypatch.setattr(audio, "mic_chunks", chunks)
    monkeypatch.setattr("freefall.audio.session.desktop_unlocked", lambda: True)
    monkeypatch.setattr("freefall.audio.session.platform", "win32")  # no microphone sessions on Linux yet
    stt = SimpleNamespace(name="fake", transcribe=AsyncMock(side_effect=WORDS))
    monkeypatch.setattr(audio, "make_stt", lambda *_: stt)
    args = cli.build_parser().parse_args(["run", "--continuous", "--live", "--voice", "--no-tap"])
    cfg = Config(provider="fake:demo", decider="local", data_dir=str(tmp_path), runs_dir=str(tmp_path))
    asyncio.run(cli._run_async(args, cfg))
    with closing(TaskStore(tmp_path / "tasks.sqlite")) as store:
        assert [t.status for t in store.list()] == ended
