"""A question answered by voice: only a clear yes, said while the microphone is
open for that question and not taken back, is a yes.
Offline: synthetic sound and a fake speech model."""

import asyncio

import pytest
from brain_host import as_brain_host
from test_live import silence, tone
from test_server import DELETE, ack, client, send, until

from freefall.audio import local_speech
from freefall.audio.answer import HINTS, MAX_ANSWER_S, AnswerEar, question_kind, spoken_answer
from freefall.audio.stt import FakeSTT
from freefall.server.session import HEADER

SEND = 'press #12 (button "Send")'


@pytest.mark.parametrize(
    ("said", "answer"),
    [
        ("Yes.", "yes"),
        ("Yes, please!", "yes"),
        ("yes, go ahead", "yes"),
        ("No.", "no"),
        ("No, don't send it", "no"),
        ("Don't.", "no"),
        ("no problem, go ahead", "no"),
        ("Nein", "no"),
        ("Stop!", "stop"),
        ("no, stop", "stop"),
        ("Cancel that", "stop"),
        # Not clearly an answer: the question stays open.
        ("", ""),
        ("[BLANK_AUDIO]", ""),
        ("Okay.", ""),
        ("sure", ""),
        ("Yes?", ""),
        ("Yes?!", ""),
        ('"Yes?"', ""),
        ("Yes...", ""),
        ("Yes (but not that one)", ""),
        ("Yes [inaudible]", ""),
        ("yes he said that yesterday", ""),
        ("I would say yes", ""),
        ("yesterday", ""),
        ("Thank you.", ""),
        ("now", ""),
    ],
)
def test_only_a_clear_sentence_is_an_answer(said, answer):
    assert spoken_answer(said) == answer


@pytest.mark.parametrize(
    ("question", "reason", "kind"),
    [
        (SEND, "", "send"),
        ('press #3 (button "Send message")', 'target is button "Send message"', "send"),
        ("press return", "sends: return", "send key"),
        ('press #4 (button "Delete selected")', "", "delete"),
        ('press #2 (button "Pay now")', "", "pay"),
        ('press #2 (button "Send $500")', "", "pay"),
        ('press #7 (text field "Password")', "", "password"),
        ("press ctrl+w", "quits or closes: control+w", "close"),
        ('press #5 (button "Don\'t Save")', "", "close"),
        # Not known to be a plain send, so never a bare yes.
        ("click 100 200", "", "other"),
        ("press #9", "", "other"),
        ('press #12 (button "Send") (held: shift)', "", "other"),
        *(
            (f'press #5 (button "{name}")', "", "other")
            for name in (
                "Send 500", "Replace", "Overwrite", "Empty Recycle Bin", "Reset this PC", "Clear all", "Donate",
                "Book now", "Sign out", "Deactivate account", "Löschen", "Bezahlen", "Supprimer", "Senden", "",
            )
        ),
        ("press #5", "no usable risk score: fake", "other"),
        ("run terminal", "starts another Freefall agent", "other"),
        # Two kinds at once: neither word says it all.
        ('press #5 (button "Delete card and pay")', "", "other"),
        ('press #5 (button "Remove and order again")', "", "other"),
    ],
)  # fmt: skip
def test_a_bare_yes_is_only_for_a_plain_send(question, reason, kind):
    assert question_kind(question, reason, app="Outlook") == kind
    assert (spoken_answer("Yes.", kind) == "yes") is (kind == "send")
    assert spoken_answer("No.", kind) == "no" and spoken_answer("Stop.", kind) == "stop"


def test_what_a_line_types_decides_nothing():
    line = 'type "del /s /q *.* & exit"'
    assert question_kind(line, "risk 0.90 >= 0.5", box="") == "other"
    assert question_kind('type #7 "delete it"', "", box='text field "Password"') == "password"
    assert question_kind('type "password"', "", box='text field "Search"') == "other"
    assert question_kind(line, "", box='text field "Delete"') == "other"


@pytest.mark.parametrize("app", ["Bank of Example", "MyBanking", "PayPal", "Cash App", "Crypto.com"])
def test_send_in_a_money_app_needs_a_typed_yes(app):
    assert question_kind(SEND, "", app=app) == "other"


@pytest.mark.parametrize("app", ["", "Google Chrome", "Coinbase", "Revolut", "MetaMask", "Some new app"])
def test_send_in_an_app_we_do_not_know_needs_the_longer_yes(app):
    kind = question_kind(SEND, "", app=app)
    assert spoken_answer("Yes.", kind) == "" and spoken_answer("Yes, send it.", kind) == "yes"
    for known in ("Outlook", "WhatsApp", "ms-teams"):
        assert question_kind(SEND, "", app=known) == "send"


def test_a_serious_yes_says_what_it_does():
    for kind, clear in [
        ("delete", "Yes, delete it."),
        ("pay", "Yes, please pay."),
        ("password", "Yes, type my password."),
        ("close", "Yes, close it."),
        ("send key", "Yes, send it."),
    ]:
        assert spoken_answer(clear, kind) == "yes"
        assert all(
            spoken_answer(clear, other) == "" for other in ("delete", "pay", "password", "other") if other != kind
        )
    for hint in HINTS.values():  # heard from the speaker, whole or cut at a pause
        words = hint.split()
        for i in range(len(words)):
            for j in range(i + 1, len(words) + 1):
                piece = " ".join(words[i:j])
                assert all(spoken_answer(piece, kind) != "yes" for kind in HINTS), piece


async def hear(*parts, kind="send", delay=0.0):
    """The answer to `parts`, seconds of quiet (a number) or something said
    (seconds, words), fed in 20 ms steps. None: no answer."""
    words = iter([p[1] for p in parts if isinstance(p, tuple) and p[1] is not None])

    async def transcribe(pcm):
        assert len(pcm) <= MAX_ANSWER_S * 48000
        await asyncio.sleep(delay)
        return next(words)

    ear = AnswerEar(transcribe, kind)
    task = asyncio.create_task(ear.answer())
    for part in parts:
        pcm = tone(part[0]) if isinstance(part, tuple) else silence(part)
        for i in range(0, len(pcm), 960):
            ear.feed(pcm[i : i + 960])
            await asyncio.sleep(0)
    await asyncio.sleep(delay * 3 + 0.02)
    if task.done():
        return task.result()
    task.cancel()
    return None


# None as the words: this piece must never reach the speech model.
@pytest.mark.parametrize(
    ("parts", "answer"),
    [
        ([0.4, (0.5, "yes"), 2.0], "yes"),
        ([0.4, (0.5, "no"), 0.6], "no"),
        ([0.4, (0.5, "hm"), 0.8, (0.5, "yes"), 2.0], "yes"),
        ([0.4, (0.5, "yes"), 1.2], None),  # still inside the second after it
        ([0.4, (0.5, "yes"), 0.6, (0.5, "no wait"), 2.0], "no"),
        ([0.4, (0.5, "yes"), 0.7, (0.8, "but only the first one"), 2.0], None),
        ([0.4, (0.5, "yes"), 0.6, (0.5, "stop"), 2.0], "stop"),
        ([(0.6, None), 2.0], None),  # already under way when the microphone opened
        ([(0.6, None), 0.8, (0.5, "yes"), 2.0], "yes"),
        ([0.4, (0.03, None), 2.0], None),  # a click
        ([0.4, (MAX_ANSWER_S + 1, None), 2.0], None),
        ([0.4, (20.6, None), 2.0], None),  # cut by the 20 s limit, and its last piece
        # A soft sentence under way, heard only in bits, is not the quiet before an answer.
        ([(0.06, None), 0.06] * 8 + [(0.5, "yes"), 2.0], None),
        # The "no" begins just before the yes would count, and is not a piece yet then.
        ([0.4, (0.5, "yes"), 1.46, (0.5, "no wait"), 2.0], "no"),
        ([0.4, (0.5, "yes"), 1.46, (0.05, None), 1.0], "yes"),  # only a click
    ],
)
@pytest.mark.parametrize("delay", [0.0, 0.05])
def test_when_a_yes_counts(parts, answer, delay):
    assert asyncio.run(hear(*parts, delay=delay)) == answer


def test_a_yes_that_says_too_little_gets_a_hint():
    assert asyncio.run(hear(0.4, (0.5, "yes"), 2.0, kind="delete")) == "hint"
    assert asyncio.run(hear(0.4, (0.5, "yes replace it"), 2.0, kind="other")) == "hint"
    assert asyncio.run(hear(0.4, (0.5, "yes delete it"), 2.0, kind="delete")) == "yes"


async def speak(ws, *parts):
    n = 0
    for part in parts or (silence(0.4), tone(0.5), silence(2)):
        for i in range(0, len(part), 960):
            await ws.send(HEADER.pack(2, 0.5, n) + part[i : i + 960])
            n += 1


@pytest.mark.parametrize("said", ["yes delete it", "no thanks", "stop", "yes please"])
def test_a_spoken_answer_closes_the_question(monkeypatch, said):
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt = "fake:" + said
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            q = await until(ws, "confirm.request")
            await send(ws, "confirm.listen", confirm_id=q["confirm_id"])
            await speak(ws)
            if said == "yes please":  # deleting needs its word
                assert (await until(ws, "say"))["text"] == HINTS["delete"]
                s.cfg.stt = "fake:yes delete it"
                await speak(ws)  # the hint read out, or anything else: nobody listens now
                await send(ws, "input.audio.end")
                await send(ws, "confirm.listen", confirm_id=q["confirm_id"])
                assert not work.done()
                await speak(ws)
            if said == "stop":  # the whole task ends, not only this step
                with pytest.raises(ValueError, match="interrupted"):
                    await asyncio.wait_for(work, 5)
            elif said == "no thanks":
                assert "denied" in (await asyncio.wait_for(work, 5))[-1]
            else:
                await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
                assert "(ok)" in (await asyncio.wait_for(work, 5))[-1]
            # The microphone is still open: that sound is not push to talk.
            await speak(ws)
            await send(ws, "input.audio.end")
            await send(ws, "client.state", held=[])
            await asyncio.sleep(0.05)
            assert not s.audio and s.ear is None and not s.ear_open and s.transcription is None
            assert s.question is None

    asyncio.run(run())


@pytest.mark.parametrize("text", ["close the door", "delete it"])
def test_the_typed_text_is_not_read_for_the_question(monkeypatch, text):
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            work = asyncio.create_task(s.call("act", lines=[f'type "{text}\\n"']))
            q = await until(ws, "confirm.request")
            assert s.question == (q["confirm_id"], "other")
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            await asyncio.wait_for(work, 5)

    asyncio.run(run())


def test_sound_after_live_ends_is_not_push_to_talk(monkeypatch):
    """Live has the microphone. When it ends, what the question's microphone
    still sends starts no request and answers nothing."""
    as_brain_host(monkeypatch, "macos")

    class Live:
        audio_overrun = False
        heard = b""

        def feed_audio(self, payload):
            self.heard += payload

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt = "fake:yes delete it"
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            q = await until(ws, "confirm.request")
            s.live = live = Live()
            await send(ws, "confirm.listen", confirm_id=q["confirm_id"])
            await speak(ws)
            while not live.heard:
                await asyncio.sleep(0.01)
            assert s.ear is None
            await send(ws, "client.state", held=[])
            await asyncio.sleep(0.05)
            s.live = None
            await speak(ws)
            await send(ws, "input.audio.end")
            await send(ws, "client.state", held=[])
            await asyncio.sleep(0.1)
            assert not s.audio and not s.ear_open and s.transcription is None
            assert s.question == (q["confirm_id"], "delete") and not work.done()
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            assert "denied" in (await asyncio.wait_for(work, 5))[-1]

    asyncio.run(run())


def test_sound_before_the_microphone_opens_is_no_answer(monkeypatch):
    """One yes answers one question: the next opens its own microphone."""
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt = "fake:yes delete it"
            work = asyncio.create_task(s.call("act", lines=[DELETE, DELETE]))
            first = await until(ws, "confirm.request")
            await send(ws, "confirm.listen", confirm_id=first["confirm_id"])
            await speak(ws)
            await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
            second = await until(ws, "confirm.request")
            await speak(ws)  # the first microphone, still open
            await send(ws, "confirm.listen", confirm_id=first["confirm_id"])  # and an old question
            await speak(ws)
            await send(ws, "input.audio.end")
            while s.ear_open:  # all of it has arrived
                await asyncio.sleep(0.01)
            await asyncio.sleep(0.1)
            assert not work.done() and s.question[0] == second["confirm_id"]
            await send(ws, "confirm.listen", confirm_id=second["confirm_id"])
            while s.ear is None:
                await asyncio.sleep(0.01)
            await send(ws, "confirm.reply", confirm_id=second["confirm_id"], approved=False)
            result = await asyncio.wait_for(work, 5)
            assert "(ok)" in result[0] and "denied" in result[-1]
            assert s.ear is None and s.ear_task is None and not s.audio  # typed: nobody listens on

    asyncio.run(run())


def test_no_hosted_service_hears_an_answer(monkeypatch):
    as_brain_host(monkeypatch, "macos")
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)
    used = []
    monkeypatch.setattr("freefall.server.session.make_stt", lambda spec, cfg: used.append(spec) or FakeSTT("yes"))

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt, s.cfg.stt_early = "openai:gpt-4o-mini-transcribe", "on"
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            q = await until(ws, "confirm.request")
            await send(ws, "confirm.listen", confirm_id=q["confirm_id"])
            assert "Type the answer" in (await until(ws, "error", code="voice_answer"))["message"]
            await speak(ws)
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            assert "denied" in (await asyncio.wait_for(work, 5))[-1]
            await send(ws, "confirm.listen", confirm_id=q["confirm_id"])  # it crossed the answer
            await speak(ws)
            await send(ws, "input.audio.end")
            await send(ws, "client.state", held=[])
            await asyncio.sleep(0.05)
            assert not used and not s.audio

    asyncio.run(run())


def test_push_to_talk_is_unchanged_without_the_message(monkeypatch):
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt = "fake:yes delete it"
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            await speak(ws, tone(0.5))  # held while the question opens
            q = await until(ws, "confirm.request")
            await speak(ws, tone(0.5), silence(2))
            await asyncio.sleep(0.05)
            assert not work.done() and len(s.audio) == 3 * 48000
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            await asyncio.wait_for(work, 5)

    asyncio.run(run())
