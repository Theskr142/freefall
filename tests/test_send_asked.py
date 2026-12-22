""" "Text Sarah that I am running late" is itself the yes to that one send, where
the app that started the brain turned it on. Offline: a scripted planner and a
scripted Windows client over a local socket."""

import asyncio
import json
from io import BytesIO

import pytest
from PIL import Image
from brain_host import as_brain_host
from test_order import REQUEST, chat
from test_server import client, send

from freefall.providers.fake import FakeProvider
from freefall.safety.gate import Verdict
from freefall.server import session as server
from freefall.server.dispatch import WireGate
from freefall.server.session import HEADER

ON = dict(
    target_app="Signal", capture="app", platform="windows", capabilities=["ax.query", "ax.elements", "send.asked"]
)
SCRIPT = ['type #3 "I am running late"\npress #4\n', 'done "sent"']


def jpeg(seq):
    buf = BytesIO()
    Image.new("RGB", (1100, 800), "white").save(buf, "JPEG")
    return HEADER.pack(1, 0.5, seq) + buf.getvalue()


class Chat:
    """The client: does what it is told and notes what reached the app."""

    def __init__(self, ws, session, **does):
        self.ws, self.s, self.does = ws, session, does
        self.app = chat("")
        self.ran, self.said, self.asked = [], [], []
        self.read = 0  # times the brain read the app

    @property
    def kinds(self):
        return [kind for kind, _ in self.asked]

    async def show(self):
        elements = [dict(e, n=n) for n, e in enumerate(self.app, 1)]
        await self.ws.send(jpeg(20))
        await send(self.ws, "media.frame.meta", seq=20, display=0)
        table = dict(table="t1", frame_seq=20, frame=[1100, 800], elements=elements)
        await send(self.ws, "ax.elements", **table)

    async def run(self, text=REQUEST, **event):
        await self.show()
        await send(self.ws, "input.text.append", text=text, **event)
        await self.until_it_ends()

    async def until_it_ends(self):
        started = False
        async with asyncio.timeout(10):
            while True:
                event = json.loads(await self.ws.recv())
                kind, d = event["type"], event["data"]
                if kind == "computer.commands":
                    for c in d["cmds"]:
                        if not c["line"].startswith("done"):
                            self.ran.append(c["line"])
                        if c["line"].startswith("type #3"):
                            self.app[2]["value"] += c["line"].split('"')[1]
                        await send(
                            self.ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)]
                        )
                elif kind == "ax.query":
                    self.read += 1
                    await self.on("read", self.read)
                    await send(
                        self.ws, "ax.result", query_id=d["query_id"], app="Signal", elements=self.app, frame=[1100, 800]
                    )
                elif kind == "say":
                    self.said.append(d["text"])
                    await self.on("say", d["text"])
                elif kind == "confirm.request":
                    self.asked.append((d["about"], d["summary"]))
                    await send(
                        self.ws, "confirm.reply", confirm_id=d["confirm_id"], approved=self.does.get("yes", False)
                    )
                elif kind == "computer.label.updated":
                    started |= d["label"] == "Thinking"
                    if started and d["label"] in ("Listening", "Paused"):
                        return

    async def on(self, what, value):
        if what in self.does:
            await self.does[what](self, value)


@pytest.fixture(autouse=True)
def quick(monkeypatch):
    monkeypatch.setattr(server, "SEND_WAIT_S", 0.3)


def go(monkeypatch, script=SCRIPT, request=REQUEST, event=None, create=None, mode="background", **does):
    as_brain_host(monkeypatch, (create or {}).get("platform", "windows"))
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: FakeProvider(script=script))

    async def run():
        async with client(mode, **{**ON, **(create or {})}) as (ws, s):
            c = Chat(ws, s, **does)
            await c.run(request, **(event or {}))
            assert s.order is None
            return c

    return asyncio.run(run())


PRESS = "press #4"
ASKED = [("send", 'press #4 (button "Send"), Message Sarah Cohen: "I am running late"')]


def test_the_send_the_user_asked_for_goes_out_after_saying_so(monkeypatch):
    c = go(monkeypatch)
    assert c.asked == []
    assert c.said == ["Sending to Sarah Cohen: I am running late"]
    assert c.ran == ['type #3 "I am running late"', PRESS]
    assert c.read == 2, "before it says so and again before it goes out"


@pytest.mark.parametrize(
    "create",
    [
        dict(capabilities=["ax.query", "ax.elements"]),  # the setting is off
        dict(owner_token=None),  # not the app that started the brain
        dict(platform="linux"),
        dict(capture="screen"),
    ],
)
def test_it_is_off_everywhere_else(monkeypatch, create):
    c = go(monkeypatch, create=create)
    assert c.kinds == ["send"] and PRESS not in c.ran and not c.said


def test_a_replay_a_browser_and_other_words_ask(monkeypatch):
    assert go(monkeypatch, event=dict(replay=True)).asked == ASKED
    assert go(monkeypatch, create=dict(target_app="Google Chrome")).asked == ASKED
    assert go(monkeypatch, request="Text Sarah Cohen that I'm not coming").asked == ASKED
    assert go(monkeypatch, request="Text Dana that I'm running late").asked == ASKED
    c = go(monkeypatch, request="Tell me what Sarah wrote", yes=True)
    assert c.asked == ASKED and c.ran[-1] == PRESS  # a yes still sends


def test_a_slow_app_gets_one_press_for_one_request(monkeypatch):
    # The message is still in the box a turn later, so the model presses again.
    c = go(monkeypatch, [SCRIPT[0], "press #4\n", 'done "sent"'])
    assert c.asked == ASKED and c.ran == ['type #3 "I am running late"', PRESS]


def test_one_request_is_one_send(monkeypatch):
    again = ['type #3 "I am running late"\npress #4\npress #4\n', 'done "sent"']
    c = go(monkeypatch, again)
    assert c.ran == ['type #3 "I am running late"', PRESS]
    assert len(c.said) == 1 and len(c.asked) <= 1


def test_only_what_was_typed_last_is_sent(monkeypatch):
    # Another click or key in between: the box may not be what it was.
    c = go(monkeypatch, ['type #3 "I am running late"\nclick 500 310\npress #4\n', 'done "sent"'])
    assert c.asked == ASKED and not c.said and PRESS not in c.ran
    # Nothing typed at all, although the words are there.
    c = go(monkeypatch, ["press #4\n", 'done "sent"'])
    assert c.asked == [("send", 'press #4 (button "Send")')] and not c.said


def test_a_money_app_always_asks(monkeypatch):
    c = go(monkeypatch, create=dict(target_app="PayPal"))
    assert c.kinds == ["other"] and not c.said and PRESS not in c.ran


def test_after_any_question_the_send_asks_too(monkeypatch):
    script = ["press ctrl+w\n", *SCRIPT]
    c = go(monkeypatch, script, yes=True)
    assert c.kinds == ["close", "send"] and not c.said


def test_what_changes_while_it_waits_is_not_sent(monkeypatch):
    async def other_words(c, _):
        c.app[2]["value"] = "I quit"

    async def other_chat(c, _):
        c.app[2]["title"] = "Message Dana"

    async def a_file(c, _):
        c.app.append(dict(role="text", title="plan.pdf", x=310, y=660, w=90, h=20))

    for change in (other_words, other_chat, a_file):
        c = go(monkeypatch, say=change)
        assert len(c.said) == 1 and c.kinds == ["send"] and PRESS not in c.ran, change
        if change is other_words:  # the question says what is there now
            assert c.asked[0][1].endswith(': "I quit"')


def test_any_word_or_sound_from_the_user_while_it_waits_ends_it(monkeypatch):
    async def types(c, _):
        await send(c.ws, "input.text.append", text="hmm")

    async def talks(c, _):
        await c.ws.send(HEADER.pack(2, 0.5, 1) + b"\0\0" * 480)

    async def says_nothing_clear(c, _):
        await send(c.ws, "input.text.append", text="[noise]", spoken=True)

    async def lets_go(c, _):
        await send(c.ws, "input.audio.end")

    for says in (types, talks, says_nothing_clear, lets_go):
        c = go(monkeypatch, say=says)
        assert len(c.said) == 1 and c.asked == ASKED and PRESS not in c.ran, says

    async def stops(c, _):
        await send(c.ws, "computer.input.nack", scope="escape", cmd_ids=[])

    c = go(monkeypatch, say=stops)
    assert not c.asked and PRESS not in c.ran


def test_an_app_that_does_not_answer_or_shows_too_much_asks(monkeypatch):
    async def fills_up(c, _):
        c.app += [dict(role="text", title="hello", x=1, y=1, w=9, h=9)] * 150

    assert go(monkeypatch, read=fills_up).asked == ASKED

    for answer in (None, [], [dict(chat("")[0], value=7), *chat("I am running late")[1:]]):

        async def reads(self, answer=answer):
            return answer

        with monkeypatch.context() as m:
            m.setattr(server.Session, "ax_query", reads)
            c = go(monkeypatch)
            assert c.kinds == ["send"] and not c.said, answer


def test_only_a_question_about_the_button_or_the_risk_is_answered_by_the_order(monkeypatch):
    for reason, asks in [
        ('target is button "Send"', False),
        ("risk 0.90 >= 0.5", False),
        ("no usable risk score", True),
    ]:

        def verdict(self, cmd, v, reason=reason):
            return Verdict("confirm", reason) if cmd.raw == PRESS and v.action != "allow" else v

        with monkeypatch.context() as m:
            m.setattr(WireGate, "ordered_verdict", verdict)
            c = go(monkeypatch)
        assert bool(c.asked) is asks and (PRESS in c.ran) is not asks, reason


def test_spoken_words_order_a_send_and_a_later_request_does_not_use_it(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: FakeProvider(script=SCRIPT))

    async def run():
        async with client("background", **ON) as (ws, s):
            c = Chat(ws, s)
            await c.run(spoken=True)
            assert c.ran[-1] == PRESS and not c.asked and len(c.said) == 1
            # The next request says nothing about sending.
            c.app = chat("")
            c.ran.clear()
            await c.run("What is new in Signal")
            assert c.asked == ASKED and PRESS not in c.ran
            # And neither do words that were not the user's own.
            c.app = chat("")
            await s.start(REQUEST)
            assert s.order is None
            await s.stop()

    asyncio.run(run())
