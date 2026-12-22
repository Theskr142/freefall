"""In Windows Background the app refuses every shortcut with Ctrl, Alt, Shift
or Win, so "undo" or "next tab" cannot run as an instant command there: the
model does it another way. Everything else that ran without a model still does.
No model, network or real input: the planner is a stand-in."""

import asyncio
import json

import pytest

from brain_host import as_brain_host
from ws_test_server import APP_OWNER_TOKEN, owner_fields, socket_dir, ws_connection
from test_instant import ack, frame, send, until

from freefall.config import Config
from freefall.server import Hub


MODEL = 'done "the model had it"'


class Planner:
    """Answers every turn with "done" and counts the turns."""

    name = "stand-in"
    timing = None

    def __init__(self):
        self.turns = 0

    async def stream(self, *args, **kwargs):
        self.turns += 1
        yield MODEL + "\n"


def first_step(monkeypatch, text, platform, mode, app="Google Chrome"):
    """(planner turns, the first command line the client got)."""
    as_brain_host(monkeypatch, platform)
    planner = Planner()
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *a, **k: planner)
    monkeypatch.setenv("OPENAI_API_KEY", "test-key")

    async def run():
        config = Config(provider="openai:gpt-6-luna", decider="local", stt="fake:search")
        hub = Hub(config, owner_token=APP_OWNER_TOKEN)
        with socket_dir() as tmp:
            async with ws_connection(hub.websocket, tmp + "/ws") as ws:
                await send(
                    ws,
                    "session.create",
                    platform=platform,
                    target_app=app,
                    mode=mode,
                    modes=["dry-run", "background", "drive"],
                    drive_consent=True,
                    **owner_fields(),
                    displays=[dict(id=7, width_pt=64, height_pt=48, scale=2, origin=[100, 50])],
                )
                await until(ws, "computer.label.updated", label="Listening")
                await ws.send(frame())
                await send(ws, "media.frame.meta", seq=17, display=7)
                s = next(iter(hub.sessions))
                await s.ring.wait_first()
                await send(ws, "client.state", held=[], frontmost_app=app)
                await send(ws, "input.text.append", text=text)
                async with asyncio.timeout(5):
                    while True:
                        raw = await ws.recv()
                        if isinstance(raw, bytes):
                            continue
                        event = json.loads(raw)
                        if event["type"] == "computer.commands":
                            command = event["data"]["cmds"][0]
                            await ack(ws, command)
                            await s.stop()
                            return command["line"]

    line = asyncio.run(run())
    return planner.turns, line


SHORTCUTS = {
    "undo": "press control+z",
    "go back": "press alt+left",
    "go forward": "press alt+right",
    "reload": "press control+r",
    "new tab": "press control+t",
    "next tab": "press control+tab",
    "previous tab": "press control+shift+tab",
    "zoom in": "press control+=",
    "find": "press control+f",
    "press ctrl s": "press control+s",
    "press shift tab": "press shift+tab",
}


@pytest.mark.parametrize("text", SHORTCUTS)
def test_windows_background_gives_a_shortcut_to_the_model(monkeypatch, text):
    assert first_step(monkeypatch, text, "windows", "background") == (1, MODEL)


@pytest.mark.parametrize("text", SHORTCUTS)
def test_windows_drive_still_presses_it_without_a_model(monkeypatch, text):
    assert first_step(monkeypatch, text, "windows", "drive") == (0, SHORTCUTS[text])


@pytest.mark.parametrize("text, line", [("undo", "press cmd+z"), ("next tab", "press control+tab")])
def test_mac_background_still_presses_it_without_a_model(monkeypatch, text, line):
    assert first_step(monkeypatch, text, "macos", "background") == (0, line)


@pytest.mark.parametrize(
    "text, line",
    [
        ("press down", "press down"),
        ("press escape", "press escape"),
        ("scroll down", "scroll"),
        ("page down", "scroll"),
        ("type hello", 'type "hello"'),
        ("open notepad", 'open "notepad"'),
    ],
)
def test_windows_background_still_runs_the_rest_without_a_model(monkeypatch, text, line):
    turns, got = first_step(monkeypatch, text, "windows", "background")
    assert turns == 0 and got.startswith(line), got
