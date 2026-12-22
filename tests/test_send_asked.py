""" "Text Sarah that I am running late" needs no yes for that one send, where the
app that started the brain turned it on: its question goes ahead by itself. Offline: a scripted planner and a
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
        self.ran, self.went, self.asked = [], [], []  # went: questions that go ahead by themselves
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
                elif kind == "confirm.request":
                    question = (d["about"], d["summary"])
                    assert d["countdown_s"] == 60
                    if yes := "goes_ahead_s" in d:
                        self.went.append((*question, d["goes_ahead_s"]))
                        await self.on("show", d["confirm_id"])
                        yes = not self.does.get("no", False)
                    else:
                        self.asked.append(question)
                        yes = self.does.get("yes", False)
                    await send(self.ws, "confirm.reply", confirm_id=d["confirm_id"], approved=yes)
                elif kind == "computer.label.updated":
                    started |= d["label"] == "Thinking"
                    if started and d["label"] in ("Listening", "Paused"):
                        return

    async def on(self, what, value):
        if what in self.does:
            await self.does[what](self, value)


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


def test_the_send_the_user_asked_for_goes_ahead_by_itself(monkeypatch):
    c = go(monkeypatch)
    assert c.asked == []
    assert c.went == [(*ASKED[0], 3.0)]
    assert c.ran == ['type #3 "I am running late"', PRESS]
    assert c.read == 3, "to see whether it fits, for the text in the question and before it goes out"


def test_the_user_can_say_no_to_it(monkeypatch):
    c = go(monkeypatch, no=True)
    assert len(c.went) == 1 and not c.asked and PRESS not in c.ran


def test_a_client_that_cannot_show_it_sends_nothing(monkeypatch):
    # No answer: the question runs out like any other.
    async def request(self, key, kind, timeout, **data):
        if kind == "confirm.request":
            assert timeout == 60 and data["goes_ahead_s"] == 3.0
            return None
        return await real(self, key, kind, timeout, **data)

    real = server.Session.request
    monkeypatch.setattr(server.Session, "request", request)
    c = go(monkeypatch)
    assert PRESS not in c.ran and not c.asked


def test_a_long_message_gets_time_to_be_read(monkeypatch):
    words = " ".join(["we are still on the way"] * 7)
    c = go(monkeypatch, [f'type #3 "{words}"\npress #4\n', 'done "sent"'], f"Text Sarah Cohen that {words}")
    assert c.went[0][2] == round((len(words) + len("Sarah Cohen")) / 15, 1) > 11 and c.ran[-1] == PRESS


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
    assert c.kinds == ["send"] and PRESS not in c.ran and not c.went


def test_while_live_connects_a_send_asks_and_what_is_said_ends_the_order(monkeypatch):
    as_brain_host(monkeypatch, "windows")

    async def run():
        async with client("background", **ON) as (_, s):
            assert s.takes_orders
            s.order = order = object()
            s.live_connecting = asyncio.create_task(asyncio.sleep(60))
            try:
                assert not s.takes_orders
                assert s.order is order
                s.media(HEADER.pack(2, 0.5, 0) + bytes(480))
                assert s.live_waiting_audio == [bytes(480)] and s.order is None
            finally:
                s.live_connecting.cancel()
                s.live_connecting = None
                s.live_waiting_audio.clear()
            assert s.takes_orders

    asyncio.run(run())


def test_a_replay_a_browser_and_other_words_ask(monkeypatch):
    assert go(monkeypatch, event=dict(replay=True)).asked == ASKED
    for app in ("Google Chrome", "Pale Moon", "Coinbase"):
        # Not a known chat or mail app: a bare yes is not enough there.
        assert go(monkeypatch, create=dict(target_app=app)).asked == [("send key", ASKED[0][1])]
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
    assert len(c.went) == 1 and len(c.asked) <= 1


def test_only_what_was_typed_last_is_sent(monkeypatch):
    # Another click or key in between: the box may not be what it was.
    c = go(monkeypatch, ['type #3 "I am running late"\nclick 500 310\npress #4\n', 'done "sent"'])
    assert c.asked == ASKED and not c.went and PRESS not in c.ran
    # Nothing typed at all, although the words are there.
    c = go(monkeypatch, ["press #4\n", 'done "sent"'])
    assert c.asked == [("send", 'press #4 (button "Send")')] and not c.went


def test_a_money_app_always_asks(monkeypatch):
    c = go(monkeypatch, create=dict(target_app="PayPal"))
    assert c.kinds == ["other"] and not c.went and PRESS not in c.ran


def test_with_a_key_held_the_send_asks(monkeypatch):
    monkeypatch.setattr(WireGate, "reported_held", lambda self: {"shift"})  # by the user's own hand
    c = go(monkeypatch)
    assert c.asked == ASKED and not c.went and PRESS not in c.ran


def test_after_any_question_the_send_asks_too(monkeypatch):
    script = ["press ctrl+w\n", *SCRIPT]
    c = go(monkeypatch, script, yes=True)
    assert c.kinds == ["close", "send"] and not c.went


def test_what_changes_while_it_waits_is_not_sent(monkeypatch):
    async def other_words(c, _):
        c.app[2]["value"] = "I quit"

    async def the_same_in_other_words(c, _):
        c.app[2]["value"] = "I'm running late!"

    async def other_chat(c, _):
        c.app[2]["title"] = "Message Dana"

    async def a_file(c, _):
        c.app.append(dict(role="text", title="plan.pdf", x=310, y=660, w=90, h=20))

    for change in (other_words, the_same_in_other_words, other_chat, a_file):
        c = go(monkeypatch, show=change)
        assert len(c.went) == 1 and c.kinds == ["send"] and PRESS not in c.ran, change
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
        c = go(monkeypatch, show=says)
        assert len(c.went) == 1 and c.asked == ASKED and PRESS not in c.ran, says

    async def stops(c, _):
        await send(c.ws, "computer.input.nack", scope="escape", cmd_ids=[])

    c = go(monkeypatch, show=stops)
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
            assert c.kinds == ["send"] and not c.went, answer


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
            assert c.ran[-1] == PRESS and not c.asked and len(c.went) == 1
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


def test_something_said_into_the_question_ends_it_and_a_spoken_yes_does_not(monkeypatch):
    for words, asks in (("hmm wait a moment", True), ("yes", False), ("", False)):
        with monkeypatch.context() as m:

            async def transcribe(self, pcm, rate, words=words):
                return words

            m.setattr("freefall.audio.stt.FakeSTT.transcribe", transcribe)

            async def speaks(c, key, asks=asks, words=words):
                await send(c.ws, "confirm.listen", confirm_id=key)
                quiet, loud = b"\0\0" * 12000, b"\0\x20\0\xe0" * 6000
                for n, pcm in enumerate((quiet, loud if words else quiet, quiet, quiet, quiet)):
                    await c.ws.send(HEADER.pack(2, 0.5, n) + pcm)
                if not asks:
                    await asyncio.sleep(0.2)  # the spoken yes is there before the time is up

            create = dict(capabilities=[*ON["capabilities"], "voice.answer"], stt="fake:")
            c = go(m, create=create, show=speaks)
            assert len(c.went) == 1 and bool(c.asked) is asks and (PRESS in c.ran) is not asks, words


@pytest.mark.parametrize("begun_ms", [0, 40, 80, 120])
@pytest.mark.parametrize("rest", ["none", "still speaking", "finished"])
def test_a_no_said_as_it_goes_ahead_stops_it(monkeypatch, begun_ms, rest):
    """The microphone is always a little late: a "no" at the end of the count is
    only the start of a sound, or nothing yet, when the client's yes arrives."""

    async def transcribe(self, pcm, rate):
        return "no"

    def sound(quiet_ms, loud_ms):  # in blocks of 20 ms, as a microphone sends it
        return [b"\0\0" * 480] * (quiet_ms // 20) + [b"\0\x20\0\xe0" * 240] * (loud_ms // 20)

    async def show(c, key):
        await send(c.ws, "confirm.listen", confirm_id=key)
        for n, pcm in enumerate(sound(500, begun_ms)):
            await c.ws.send(HEADER.pack(2, 0.5, n) + pcm)

    async def ax_query(self):
        found = await real(self)
        if rest != "none" and self.ear is not None:
            for pcm in sound(0, 400) + sound(700 if rest == "finished" else 0, 0):
                self.ear.feed(pcm)
            await asyncio.sleep(0.05)
        return found

    monkeypatch.setattr("freefall.audio.stt.FakeSTT.transcribe", transcribe)
    monkeypatch.setattr("freefall.server.session.HEAR_OUT_S", 0.3)
    real = server.Session.ax_query
    monkeypatch.setattr(server.Session, "ax_query", ax_query)
    create = dict(capabilities=[*ON["capabilities"], "voice.answer"], stt="fake:")
    c = go(monkeypatch, create=create, show=show)
    silent = not begun_ms and rest == "none"
    heard = not begun_ms and rest == "finished"
    assert len(c.went) == 1 and (PRESS in c.ran) is silent
    assert c.asked == ([] if silent or heard else ASKED)


@pytest.mark.parametrize("begun_ms", [40, 200])
@pytest.mark.parametrize(
    ("words", "sent", "asks"),
    [
        ("yes", True, False),
        ("no", False, False),
        ("stop", False, False),
        ("hmm wait a moment", False, True),
        ("yes, and then", False, True),
        ("microphone closed", False, True),
        ("still speaking", False, True),
    ],
)
def test_who_speaks_as_it_goes_ahead_is_heard_out(monkeypatch, begun_ms, words, sent, asks):
    """The count ends in the middle of a word, and the microphone stays open."""

    async def transcribe(self, pcm, rate):
        await asyncio.sleep(0.05)
        return words

    late = []

    async def sound(c, first, *blocks):  # (loud, ms), in blocks of 20 ms
        n = first
        for loud, ms in blocks:
            for _ in range(ms // 20):
                await c.ws.send(HEADER.pack(2, 0.5, n) + (b"\0\x20\0\xe0" * 240 if loud else b"\0\0" * 480))
                n += 1

    async def rest(c):
        await asyncio.sleep(0.1)  # the client's own yes went first
        if words == "microphone closed":
            await send(c.ws, "input.audio.end")
        else:
            await sound(c, 100, (True, 400), (False, 0 if words == "still speaking" else 2000))

    async def show(c, key):
        await send(c.ws, "confirm.listen", confirm_id=key)
        await sound(c, 0, (False, 500), (True, begun_ms))
        late.append(asyncio.create_task(rest(c)))

    monkeypatch.setattr("freefall.audio.stt.FakeSTT.transcribe", transcribe)
    monkeypatch.setattr("freefall.server.session.HEAR_OUT_S", 1.0)
    create = dict(capabilities=[*ON["capabilities"], "voice.answer"], stt="fake:")
    c = go(monkeypatch, create=create, show=show)
    assert len(c.went) == 1 and (PRESS in c.ran) is sent
    assert c.asked == (ASKED if asks else [])


def test_a_microphone_that_closes_in_the_middle_of_a_word_asks(monkeypatch):
    """The word began while the app was read again, the last thing before it goes out."""
    chats = []

    async def show(c, key):
        chats.append(c)
        await send(c.ws, "confirm.listen", confirm_id=key)
        for n in range(25):
            await c.ws.send(HEADER.pack(2, 0.5, n) + b"\0\0" * 480)

    async def ax_query(self):
        found = await real(self)
        if self.ear is not None:
            for _ in range(2):
                self.ear.feed(b"\0\x20\0\xe0" * 240)
            await send(chats[0].ws, "input.audio.end")
            await asyncio.sleep(0.1)
        return found

    real = server.Session.ax_query
    monkeypatch.setattr(server.Session, "ax_query", ax_query)
    create = dict(capabilities=[*ON["capabilities"], "voice.answer"], stt="fake:")
    c = go(monkeypatch, create=create, show=show)
    assert len(c.went) == 1 and PRESS not in c.ran and c.asked == ASKED


def test_a_sound_that_was_no_word_does_not_stop_it(monkeypatch):
    late = []

    async def show(c, key):
        async def rest():
            await asyncio.sleep(0.1)
            for n in range(30, 80):
                await c.ws.send(HEADER.pack(2, 0.5, n) + b"\0\0" * 480)

        await send(c.ws, "confirm.listen", confirm_id=key)
        for n in range(27):  # half a second of quiet, then 40 ms of sound
            await c.ws.send(HEADER.pack(2, 0.5, n) + (b"\0\x20\0\xe0" * 240 if n > 24 else b"\0\0" * 480))
        late.append(asyncio.create_task(rest()))

    create = dict(capabilities=[*ON["capabilities"], "voice.answer"], stt="fake:")
    c = go(monkeypatch, create=create, show=show)
    assert len(c.went) == 1 and PRESS in c.ran and not c.asked
