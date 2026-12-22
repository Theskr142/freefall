""" "type hello", typed into Freefall's own window, while the app it is meant for is behind another one (public #2809).

The brain makes the line itself and asks no model. What the Windows client answers to a plain `type` line there: "ok",
although the app's outer window throws the letters away, or `no_text_field` from a client that looks first. `type #N`
writes into the listed field in both. Offline: the real brain session, made-up pictures, controls and model.
"""

import asyncio
import json
import re
import time

import pytest
from websockets.exceptions import ConnectionClosed

from brain_host import as_brain_host
from freefall.providers.fake import FakeProvider
from test_server import client, frame, send

FIELD = dict(n=1, role="field", title="Text editor", x=4, y=20, w=120, h=70)
NOTHING_CHANGED = (
    "typed, but the screen shows no change. If the text is not there, click in the text field and say it again."
)


class Notepad:
    """One text field. `plain` is what a `type` line without a number does: "ok" = lost, "" = arrives, else refused."""

    def __init__(self, plain, says_when=True, picture_after=0.25):
        self.plain, self.text, self.ran = plain, "", []
        self.says_when, self.picture_after = says_when, picture_after

    def run(self, line):
        self.ran.append(line)
        if m := re.fullmatch(r'type #1 "(.*)"', line):
            self.text += m[1]
        elif m := re.fullmatch(r'type "(.*)"', line):
            if self.plain == "":
                self.text += m[1]
            elif self.plain != "ok":
                return self.plain
        return ""

    @property
    def controls(self):
        return [dict(FIELD, value=self.text) if self.text else dict(FIELD)]


class Busy(Notepad):
    """Takes the letters at once and shows them `late` seconds later, like a remote desktop or a busy page."""

    def __init__(self, late):
        self.late, self.typed, self.at = late, "", 0.0
        super().__init__("")

    @property
    def text(self):
        return self.typed if time.monotonic() - self.at > self.late else ""

    @text.setter
    def text(self, words):
        self.typed, self.at = words, time.monotonic()


async def windows_client(ws, app, answer, ended, told):
    """One loop, like the real one: a picture and the app's controls 250 ms after a step, else every second."""
    seq, tables, last, due = 17, 0, None, 0.0
    while True:
        event = None
        try:
            async with asyncio.timeout(0.1):
                event = json.loads(await ws.recv())
        except TimeoutError:
            pass
        except ConnectionClosed:
            return
        data = event["data"] if event else {}
        if event and event["type"] == "computer.commands":
            for c in data["cmds"]:
                error = app.run(c["line"])
                when = dict(at=time.monotonic()) if app.says_when else {}
                result = dict(cmd_id=c["cmd_id"], ok=not error, error=error, **when)
                await send(ws, "computer.command.results", results=[result])
            due = time.monotonic() + app.picture_after
        if event and event["type"] == "confirm.request":
            await send(ws, "confirm.reply", confirm_id=data["confirm_id"], approved=answer)
        if event and event["type"] == "error":
            told.append(data["message"])
        if event and event["type"] == "task.updated" and data["state"] in ("done", "stopped"):
            ended.set_result(data["state"])
            return
        if time.monotonic() < due:
            continue
        seq += 1
        controls, taken = app.controls, time.monotonic()
        await ws.send(frame(seq, "gray" if app.text else "white"))
        await send(ws, "media.frame.meta", seq=seq, display=7, captured=taken)
        same = controls == last
        tables += not same
        more = dict(unchanged=True) if same else dict(elements=controls)
        await send(ws, "ax.elements", table=f"t{tables}", frame_seq=seq, frame=[128, 96], **more)
        last = controls
        due = time.monotonic() + 1.0


def person_types(monkeypatch, app, words="type hello", key=True, answer=False):
    """Returns how it ended, what the person was told, and the prompts the model got."""
    as_brain_host(monkeypatch, "windows")
    asked, told = [], []

    class Model(FakeProvider):
        async def stream(self, messages, **_):
            asked.append(str(messages[-1].content))
            if len(asked) == 1 and not app.text:
                yield 'type #1 "hello"\n'
            yield 'done "hello is in the editor"\n'

    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: Model())

    async def go():
        async with client("background", platform="windows", target_app="Notepad", max_turns=6) as (ws, s):
            s.cfg.decider = "local"  # what the brain uses without an OpenAI key
            if not key:
                s.cfg.provider = "openrouter:anthropic/claude-haiku-5.5"
                monkeypatch.setattr(type(s.cfg), "api_key", lambda *_: None)
            ended = asyncio.get_running_loop().create_future()
            loop = asyncio.create_task(windows_client(ws, app, answer, ended, told))
            try:
                async with asyncio.timeout(20):
                    while s.elements.latest is None:
                        await asyncio.sleep(0.02)
                    await send(ws, "input.text.append", text=words)
                    return await ended
            finally:
                loop.cancel()
                await asyncio.gather(loop, return_exceptions=True)

    return asyncio.run(go()), told, asked


def test_text_that_shows_nowhere_is_not_called_done(monkeypatch):
    app = Notepad("ok")
    state, told, asked = person_types(monkeypatch, app)
    assert (state, app.text, asked) == ("stopped", "", [])
    assert told == [f"“type hello”: {NOTHING_CHANGED}"]


@pytest.mark.parametrize("late", [0.1, 2.0])
def test_control_letters_that_show_late_are_done(monkeypatch, late):
    app = Busy(late)
    assert person_types(monkeypatch, app) == ("done", [], [])
    assert app.typed == "hello"


def test_letters_that_show_very_late_are_looked_for_before_typing_again(monkeypatch):
    state, told, _ = person_types(monkeypatch, Busy(60))
    assert state == "stopped" and "If the text is not there" in told[0]


def test_the_model_finds_the_field_when_none_has_the_keyboard(monkeypatch):
    app = Notepad("no_text_field")
    state, told, asked = person_types(monkeypatch, app)
    assert (state, app.text, told) == ("done", "hello", [])
    assert app.ran[:2] == ['type "hello"', 'type #1 "hello"']
    assert "was refused before anything was typed" in asked[0]


def test_without_a_key_the_person_is_told_in_words(monkeypatch):
    app = Notepad("no_text_field")
    state, told, asked = person_types(monkeypatch, app, key=False)
    assert (state, app.text, asked) == ("stopped", "", [])
    assert "no_text_field" not in told[-1] and "Click in the field first" in told[-1]


def test_control_typed_at_once_when_the_app_is_in_front(monkeypatch):
    app = Notepad("")
    state, told, asked = person_types(monkeypatch, app)
    assert (state, app.text, asked, told) == ("done", "hello", [], [])


@pytest.mark.parametrize("why", ["stale_target", "app_not_responding: the app does not answer"])
def test_not_handed_over_when_something_may_have_gone_out(monkeypatch, why):
    app = Notepad(why)
    state, told, asked = person_types(monkeypatch, app)
    assert (state, app.text, asked, app.ran) == ("stopped", "", [], ['type "hello"'])
    assert "app_not_responding" not in told[-1]


@pytest.mark.parametrize(
    "app", [Notepad("", picture_after=3.0), Notepad("ok", says_when=False)], ids=["slow PC", "old app"]
)
def test_control_no_claim_without_a_later_picture_and_its_time(monkeypatch, app):
    state, told, asked = person_types(monkeypatch, app)
    assert (state, asked, told, len(app.ran)) == ("done", [], [], 1)


@pytest.mark.parametrize("answer", [True, False])
def test_control_a_space_still_asks_first_and_a_no_stays_a_no(monkeypatch, answer):
    # A space presses whatever has the keyboard, and the Windows app does not say what that is.
    app = Notepad("")
    state, told, asked = person_types(monkeypatch, app, words="type hello world", answer=answer)
    assert asked == []
    assert (state, app.text) == (("done", "hello world") if answer else ("stopped", ""))
    assert told == ([] if answer else ["“type hello world” did not run: blocked by the safety gate"])
