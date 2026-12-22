"""The Windows and Linux apps print what Live says and what it heard, each text
once it is final, and their voice is off unless it is asked for. Gemini sends
turnComplete when the voice would have ended, long after the answer is whole.
The real Gemini backend and Live agent, no service, no sound."""

import asyncio
import base64
from types import SimpleNamespace

import pytest

from freefall.live.agent import OUT_RATE, LiveAgent
from freefall.live.gemini import GeminiLiveBackend

MAIL = "The mail is from Anna. " + "She moves the meeting. " * 40 + "Bring the figures."
SOUND = {"inlineData": {"mimeType": "audio/pcm", "data": base64.b64encode(bytes(2 * OUT_RATE)).decode()}}  # a second


def server(**content):
    return {"serverContent": content}


def user(text, **more):
    return server(inputTranscription={"text": text, **more})


def answer(text):
    return server(modelTurn={"parts": [SOUND]}, outputTranscription={"text": text})


WHOLE = server(generationComplete=True)
PLAYED = server(turnComplete=True, interactionStatus="IDLE")
OVER = server(interrupted=True)
CALL = {"toolCall": {"functionCalls": [{"id": "c1", "name": "say", "args": {"text": MAIL}}]}}


class App:
    """A client: what it prints, and when it is told to drop the voice."""

    def __init__(self, platform="windows", speak=False):
        self.printed, self.partial, self.dropped, self.sounds, self.answers = [], [], 0, 0, []
        draws = {"draw"} if platform == "macos" else set()
        clock = SimpleNamespace(now=lambda: 1.0)
        self.s = SimpleNamespace(platform=platform, capabilities=draws, mode="dry-run", clock=clock, live=None)
        self.s.emit, self.s.emit_media = self.emit, self.emit_media
        self.backend = GeminiLiveBackend(api_key="made-up")
        self.backend.session = self
        self.agent = LiveAgent(self.s, self.backend, None, None, speak=speak)

    async def emit(self, kind, **data):
        if kind == "live.transcript":
            (self.printed if data["final"] else self.partial).append((data["role"], data["text"]))
        elif kind == "say":
            self.printed.append(("say", data["text"]))
        elif kind == "live.activity" and data.get("interrupted"):
            self.dropped += 1

    async def emit_media(self, kind, payload):
        self.sounds += 1

    async def recv_message(self):
        if not self.messages:
            await asyncio.Event().wait()
        return self.messages.pop(0)

    async def send_tool_response(self, responses):
        self.answers += responses

    async def after(self, *messages):
        """What is printed once these have come, and nothing after them."""
        self.messages = [dict(m) for m in messages]
        events = asyncio.create_task(self.agent._events())
        for _ in range(50):
            await asyncio.sleep(0)
        events.cancel()
        await asyncio.gather(events, *self.agent.tasks, return_exceptions=True)
        assert not self.agent.metrics.errors, self.agent.metrics.errors
        return self.printed


def printed(*messages, **how):
    app = App(**how)
    asyncio.run(app.after(*messages))
    return app.printed


def by(who, lines):
    return [text for role, text in lines if role == who]


def test_an_answer_is_printed_when_it_is_whole_and_only_once():
    heard = [user("what is the total"), answer("It is "), answer("41 euros.")]
    assert by("agent", printed(*heard)) == []
    assert by("agent", printed(*heard, WHOLE)) == ["It is 41 euros."]
    assert by("agent", printed(*heard, WHOLE, PLAYED)) == ["It is 41 euros."]


def test_a_service_that_says_only_that_the_turn_ended():
    assert by("agent", printed(user("what is it"), answer("41 euros."), PLAYED)) == ["41 euros."]
    both = server(generationComplete=True, turnComplete=True)
    assert by("agent", printed(user("what is it"), answer("41 euros."), both)) == ["41 euros."]


def test_the_late_end_of_an_answer_does_not_cut_what_the_user_says_next():
    end = server(outputTranscription={"finished": True})
    said = printed(answer("41 euros."), WHOLE, user("and with "), end, user("tax"), answer("49."), WHOLE)
    assert by("user", said) == ["and with tax"]


def test_a_long_answer_is_printed_whole_but_not_on_the_mac():
    assert by("agent", printed(answer(MAIL), WHOLE)) == [MAIL]
    assert by("agent", printed(answer(MAIL), WHOLE, platform="macos")) == []
    assert by("agent", printed(answer(MAIL), WHOLE, PLAYED, platform="macos")) == [MAIL[-400:]]


def test_a_message_for_the_screen_is_whole_and_a_cut_one_is_said():
    async def said(platform, text):
        app = App(platform)
        result = await app.agent.tool_say(text)
        return app.printed, result

    assert asyncio.run(said("linux", MAIL)) == ([("say", MAIL)], {"ok": True})
    shown, result = asyncio.run(said("macos", MAIL))
    assert shown == [("say", MAIL[:300])] and "300" in result["note"]
    shown, result = asyncio.run(said("windows", "x" * 5000))
    assert len(shown[0][1]) == 4000 and "4000" in result["note"]


@pytest.mark.parametrize(
    "pieces",
    [
        [user("what is the total")],
        [user("what is the total", finished=True)],
        [user("what is "), user("the total")],
        [user("what is "), user("the total", finished=True)],
        [user("what is "), user("the total"), server(inputTranscription={"finished": True})],
    ],
)
def test_what_live_heard_is_printed_once_and_first(pieces):
    want = [("user", "what is the total"), ("agent", "41 euros.")]
    assert printed(*pieces, answer("41 euros."), WHOLE, PLAYED) == want


def test_what_live_heard_is_printed_before_a_step():
    assert printed(user("read it to me"), CALL) == [("user", "read it to me"), ("say", MAIL)]


def test_words_that_come_after_the_answer_began():
    lines = printed(answer("It is "), user("what is it"), answer("41."), WHOLE, PLAYED)
    assert by("user", lines) == ["what is it"] and by("agent", lines) == ["It is 41."]


def test_two_questions_stay_apart():
    first = [user("one"), answer("First."), WHOLE, PLAYED]
    app = App()
    asyncio.run(app.after(*first, user("two"), answer("Second."), WHOLE, PLAYED))
    assert app.printed == [("user", "one"), ("agent", "First."), ("user", "two"), ("agent", "Second.")]
    assert by("user", app.partial) == ["one", "two"]


def test_words_spoken_into_an_answer_stay_together():
    lines = printed(
        user("read me the mail"),
        answer("The mail "),
        user("no,"),
        OVER,
        PLAYED,
        user(" the second"),
        answer("Tom."),
        WHOLE,
    )
    assert lines == [("user", "read me the mail"), ("user", "no, the second"), ("agent", "Tom.")]


@pytest.mark.parametrize("speak", [False, True])
def test_an_answer_that_was_talked_over_is_not_printed(speak):
    # Its end may still come after the sign that it was cut.
    for end in ([PLAYED], [WHOLE, PLAYED], [server(outputTranscription={"text": " tail"}, interrupted=True), PLAYED]):
        assert by("agent", printed(user("read it"), answer("The mail"), OVER, *end, speak=speak)) == []


def test_with_the_voice_on_an_answer_counts_when_it_was_played():
    # The user can still talk over it after it is whole.
    spoken = [user("read it"), answer("The mail is from Anna."), WHOLE]
    assert by("agent", printed(*spoken, speak=True)) == []
    assert by("agent", printed(*spoken, PLAYED, speak=True)) == ["The mail is from Anna."]
    app = App(speak=True)
    asyncio.run(app.after(*spoken, OVER, PLAYED))
    assert by("agent", app.printed) == [] and app.dropped == 1


@pytest.mark.parametrize("how", ["stop", "talks"])
def test_a_stop_after_the_answer_is_whole_still_drops_its_voice(how):
    async def go():
        app = App(speak=True)

        async def stop():
            pass

        app.s.stop = stop
        await app.after(user("read it"), answer("The mail is from Anna."), WHOLE)
        assert app.sounds == 1 and app.agent.playing_until > app.s.clock.now()
        await (app.agent._spoken_stop() if how == "stop" else app.agent._barge_in())
        return app

    app = asyncio.run(go())
    assert app.dropped == 1 and app.agent.playing_until < 0 and by("agent", app.printed) == []


@pytest.mark.parametrize("platform, draws", [("windows", False), ("linux", False), ("macos", True)])
def test_live_is_told_to_draw_only_where_something_is_drawn(platform, draws):
    async def go():
        app, told = App(platform), []

        async def connect(system, tools):
            told.extend((system, [t.name for t in tools]))

        app.backend.connect, app.messages = connect, []
        await app.agent.start()
        for loop in app.agent.loops:
            loop.cancel()
        await asyncio.gather(*app.agent.loops, return_exceptions=True)
        return told

    system, tools = asyncio.run(go())
    assert ("draw" in tools, "draw(lines)" in system) == (draws, draws)
    assert ("your replies as text" in system) != draws
    assert {"act", "find", "check", "say", "task"} <= set(tools) and "- task(op, text)" in system
