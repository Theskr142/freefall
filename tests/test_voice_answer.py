"""A question answered by voice: only a clear yes, said while it is open, is a yes.
Offline: synthetic sound and a fake speech model."""

import asyncio

import pytest
from brain_host import as_brain_host
from test_live import silence, tone
from test_server import DELETE, ack, client, send, until

from freefall.audio import local_speech
from freefall.audio.answer import MAX_ANSWER_S, SAY, AnswerEar, names, spoken_answer
from freefall.server.session import HEADER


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
        ("Yes...", ""),
        ("yes he said that yesterday", ""),
        ("I would say yes", ""),
        ("yesterday", ""),
        ("Thank you.", ""),
        ("now", ""),
    ],
)
def test_only_a_clear_sentence_is_an_answer(said, answer):
    assert spoken_answer(said) == answer


def test_what_cannot_be_undone_needs_its_word():
    assert names('press #4 (button "Delete selected")') == "delete"
    assert names('press #2 (button "Pay now")') == "pay"
    assert names('press #7 (text field "Password")') == "password"
    assert names("press ctrl+w quits or closes: control+w") == "close"
    assert names('press #12 (button "Send")') == names("press return") == ""
    for word, clear in [*SAY.items(), ("pay", "Yes, please pay.")]:
        assert spoken_answer(clear, word) == "yes"
        for other in ("Yes.", "go ahead", "yes, send it"):
            assert spoken_answer(other, word) == ""
        assert spoken_answer("No.", word) == "no" and spoken_answer("stop", word) == "stop"
    assert spoken_answer("Yes, delete it.", "pay") == ""


def test_the_ear_skips_noise_and_long_talk_and_stops_at_an_answer():
    async def run():
        written, heard = [], []

        async def transcribe(pcm):
            written.append(len(pcm) / 48000)
            return f"answer {len(written)}"

        async def hear(text):
            heard.append(text)
            return len(heard) == 2

        ear = AnswerEar(transcribe, hear)
        for sound in (silence(1), tone(0.03), tone(MAX_ANSWER_S + 1), tone(0.5), tone(0.5), tone(0.5)):
            for pcm in (sound, silence(1)):
                for i in range(0, len(pcm), 960):
                    ear.feed(pcm[i : i + 960])
        await asyncio.wait_for(ear.task, 3)
        assert heard == ["answer 1", "answer 2"] and all(s < MAX_ANSWER_S for s in written)

    asyncio.run(run())


async def speak(ws, seconds=1.0):
    pcm = tone(seconds) + silence(0.8)
    for n, i in enumerate(range(0, len(pcm), 960)):
        await ws.send(HEADER.pack(2, 0.5, n) + pcm[i : i + 960])


@pytest.mark.parametrize(
    ("said", "runs"), [("yes delete it", True), ("no thanks", False), ("stop", False), ("yes please", None)]
)
def test_a_spoken_answer_closes_the_question(monkeypatch, said, runs):
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", capabilities=["voice.answer"]) as (ws, s):
            s.cfg.stt = "fake:" + said
            await speak(ws)  # said before the question: push to talk, never an answer
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            q = await until(ws, "confirm.request")
            await speak(ws)
            if runs is None:  # deleting needs its word, so the question is still open
                assert "yes, delete it" in (await until(ws, "say"))["text"]
                assert not work.done() and s.ear is not None
                await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            elif runs:
                await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
            if said == "stop":  # the whole task ends, not only this step
                with pytest.raises(ValueError, match="interrupted"):
                    await asyncio.wait_for(work, 3)
            else:
                result = (await asyncio.wait_for(work, 3))[-1]
                assert ("(ok)" in result) is (runs is True), result
            assert s.ear is None

    asyncio.run(run())


@pytest.mark.parametrize("capabilities", [[], ["voice.answer"]])
def test_without_the_capability_or_a_model_here_nothing_is_an_answer(monkeypatch, capabilities):
    as_brain_host(monkeypatch, "macos")
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)
    sent = []
    monkeypatch.setattr("freefall.server.session.make_stt", lambda spec, cfg: sent.append(spec))

    async def run():
        async with client("background", capabilities=capabilities) as (ws, s):
            s.cfg.stt = "openai:gpt-4o-mini-transcribe"
            s.cfg.stt_early = False
            work = asyncio.create_task(s.call("act", lines=[DELETE]))
            q = await until(ws, "confirm.request")
            await speak(ws)
            if capabilities:
                assert "Type yes or no" in (await until(ws, "error", code="audio"))["message"]
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            assert "denied" in (await asyncio.wait_for(work, 3))[-1]
            assert not sent  # no hosted service heard it

    asyncio.run(run())
