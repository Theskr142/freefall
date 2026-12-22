""" "Open the attachment" or "open my inbox" names a thing on the screen. The
app opener is tried first without a model; when it opens nothing, nothing
has happened yet, so the model gets the same request in the same task. A bare
name ("open Notes") and every other refusal end the task as before. The planner is a stand-in."""

import asyncio
import json

import pytest

from brain_host import as_brain_host
from ws_test_server import APP_OWNER_TOKEN, owner_fields, socket_dir, ws_connection
from test_instant import ack, frame, send, until

from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.server import Hub

DONE = 'done "Opened"'
# The clients' answers when nothing was started, word for word.
MAC = "open_not_found"
ONE_APP = "off_target_app"
BACKGROUND = "background_focus: opening an app takes the foreground; use Drive mode"
NO_OPENER = "bad_command: this client cannot open apps or folders yet"
NOT_LISTED = "bad_command: this app is not on the list of apps Freefall may open"
NO_SUCH_APP = "bad_command: no app on the Start menu has this name"


class Planner:
    name = "stand-in"
    timing = None

    def __init__(self):
        self.seen = []

    async def stream(self, messages, *args, **kwargs):
        self.seen.append(messages[-1].content)
        yield DONE + "\n"


async def start(ws, hub, mode="background"):
    """A Windows session that shares the made-up app Outlook, with one frame."""
    await send(
        ws,
        "session.create",
        platform="windows",
        target_app="Outlook",
        mode=mode,
        modes=["dry-run", "background", "drive"],
        drive_consent=True,
        **owner_fields(),
        displays=[dict(id=7, width_pt=64, height_pt=48, scale=2, origin=[100, 50])],
    )
    await until(ws, "computer.label.updated", label="Listening")
    await ws.send(frame())
    await send(ws, "media.frame.meta", seq=17, display=7)
    await next(iter(hub.sessions)).ring.wait_first()
    await send(ws, "client.state", held=[], frontmost_app="Outlook")


def say(monkeypatch, text, answer=MAC, key="test-key", mode="background", model=None):
    """What the client got, the errors, the task states and the planner after
    `text`; the client answers every `open` line with `answer`."""
    as_brain_host(monkeypatch, "windows")
    planner = model or Planner()
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *a, **k: planner)
    monkeypatch.setattr("freefall.server.session.get_decider", lambda *_: FakeDecider({"risk": 0, "step_done": 0.9}))
    if key:
        monkeypatch.setenv("OPENAI_API_KEY", key)
    else:
        monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    lines, errors, states = [], [], []

    async def run():
        config = Config(provider="openai:gpt-6-luna", decider="local", stt="fake:search")
        hub = Hub(config, owner_token=APP_OWNER_TOKEN)
        with socket_dir() as tmp:
            async with ws_connection(hub.websocket, tmp + "/ws") as ws:
                await start(ws, hub, mode)
                await send(ws, "input.text.append", text=text)
                async with asyncio.timeout(10):
                    while True:
                        raw = await ws.recv()
                        if isinstance(raw, bytes):
                            continue
                        event = json.loads(raw)
                        kind, data = event["type"], event["data"]
                        if kind == "computer.commands":
                            command = data["cmds"][0]
                            lines.append(command["line"])
                            refused = answer if command["line"].startswith("open ") else None
                            await ack(ws, command, ok=refused is None, error=refused)
                        elif kind == "error":
                            errors.append(data["message"])
                        elif kind == "task.updated":
                            states.append((data["task_id"], data["state"]))
                        elif kind == "computer.label.updated" and data["label"] == "Listening" and states:
                            return

    asyncio.run(run())
    return lines, errors, states, planner


@pytest.mark.parametrize("mode", ["background", "drive"])
@pytest.mark.parametrize(
    "text, name",
    [
        ("open the attachment", "attachment"),
        ("Open the first result.", "first result"),
        ("open the last email", "last email"),
        ("open my inbox", "inbox"),
        ("open the menu", "menu"),
        ("open latest email", "latest email"),
    ],
)
def test_a_name_no_app_has_goes_to_the_model_in_the_same_task(monkeypatch, text, name, mode):
    lines, errors, states, planner = say(monkeypatch, text, mode=mode)
    assert lines == [f'open "{name}"', DONE] and errors == []
    assert len(planner.seen) == 1
    assert planner.seen[0].startswith(f"Task: {text}")
    assert f'No app or folder was opened by the name "{name}".' in planner.seen[0]
    assert len({task for task, _ in states}) == 1 and states[-1][1] == "done"


@pytest.mark.parametrize(
    "mode, answer",
    [
        ("background", BACKGROUND),
        ("background", ONE_APP),
        ("drive", ONE_APP),
        ("drive", NO_OPENER),
        ("drive", NOT_LISTED),
        ("drive", NO_SUCH_APP),
    ],
)
def test_the_windows_answers_go_to_the_model_too(monkeypatch, mode, answer):
    lines, errors, states, planner = say(monkeypatch, "open the attachment", answer=answer, mode=mode)
    assert lines == ['open "attachment"', DONE] and errors == []
    assert len(planner.seen) == 1 and states[-1][1] == "done"


def test_an_app_that_opens_needs_no_model(monkeypatch):
    lines, errors, states, planner = say(monkeypatch, "open notepad", answer=None)
    assert lines == ['open "notepad"'] and errors == [] and planner.seen == []
    assert states[-1][1] == "done"


@pytest.mark.parametrize(
    "text, answer",
    [
        ("open the attachment", "open_failed"),
        ("open the attachment", "bad_command: Freefall does not open command lines, scripts or system tools"),
        ("open the attachment", "bad_command: more than one app on the Start menu has this name"),
        (
            "open the attachment",
            "bad_command: this app's shortcut starts it with arguments, so Freefall does not",
        ),
        ("open example.com", MAC),
        ("open Notes", MAC),
        ("open Notes", NO_SUCH_APP),
        ("open Notes", BACKGROUND),
        ("open Notes", ONE_APP),
        ("open the Notes app", MAC),
        ("open my Invoices folder.", MAC),
    ],
)
def test_another_refusal_a_link_or_an_app_name_ends_the_task(monkeypatch, text, answer):
    lines, errors, states, planner = say(monkeypatch, text, answer=answer)
    assert len(lines) == 1 and len(errors) == 1 and planner.seen == []
    assert states[-1][1] == "stopped"


def test_without_a_key_the_user_reads_the_old_message(monkeypatch):
    lines, errors, states, planner = say(monkeypatch, "open the attachment", key=None)
    assert lines == ['open "attachment"'] and planner.seen == []
    assert errors == ["“open the attachment” did not run: no app or folder by that name"]
    assert states[-1][1] == "stopped"


def test_a_model_that_fails_ends_the_task_once(monkeypatch):
    class Broken(Planner):
        async def stream(self, messages, *args, **kwargs):
            self.seen.append(messages[-1].content)
            raise ValueError("made-up failure")
            yield

    lines, errors, states, _ = say(monkeypatch, "open the attachment", model=Broken())
    assert lines == ['open "attachment"'] and len(errors) == 1 and "made-up failure" in errors[0]
    assert states[-1][1] == "stopped"


@pytest.mark.parametrize("when", ["before the hand-over", "while the model thinks"])
def test_a_stop_ends_the_task_and_nothing_more_is_sent(monkeypatch, when):
    class Slow(Planner):
        thinking = None

        async def stream(self, messages, *args, **kwargs):
            self.seen.append(messages[-1].content)
            self.thinking.set()
            await asyncio.sleep(30)
            yield "click 20 20\n"

    as_brain_host(monkeypatch, "windows")
    planner = Slow()
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *a, **k: planner)
    monkeypatch.setenv("OPENAI_API_KEY", "test-key")

    async def run():
        planner.thinking = asyncio.Event()
        lines, states = [], []
        hub = Hub(Config(provider="openai:gpt-6-luna", decider="local", stt="fake:search"), owner_token=APP_OWNER_TOKEN)
        with socket_dir() as tmp:
            async with ws_connection(hub.websocket, tmp + "/ws") as ws:
                await start(ws, hub)
                await send(ws, "input.text.append", text="open the attachment")

                async def stop_while_thinking():
                    await planner.thinking.wait()
                    await send(ws, "input.text.append", text="stop", spoken=True)

                stopper = asyncio.ensure_future(stop_while_thinking()) if when.startswith("while") else None
                async with asyncio.timeout(10):
                    while "stopped" not in states:
                        raw = await ws.recv()
                        if isinstance(raw, bytes):
                            continue
                        event = json.loads(raw)
                        if event["type"] == "computer.commands":
                            command = event["data"]["cmds"][0]
                            lines.append(command["line"])
                            if stopper is None:
                                await send(ws, "input.text.append", text="stop", spoken=True)
                            await ack(ws, command, ok=False, error=NO_SUCH_APP)
                        elif event["type"] == "task.updated":
                            states.append(event["data"]["state"])
                if stopper is not None:
                    await asyncio.wait_for(stopper, 1)
                assert not next(iter(hub.sessions)).turn_busy()
        return lines, states

    lines, states = asyncio.run(run())
    assert [x for x in lines if not x.startswith("open ")] == [] and states[-1] == "stopped"
    assert len(planner.seen) == (0 if when.startswith("before") else 1)
