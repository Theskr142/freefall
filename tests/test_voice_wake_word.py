"""The optional wake word applies to each completed utterance, including follow-ups."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall import audio
from freefall.audio import wav_chunks
from freefall.audio.early import EarlyTranscriber
from freefall.cli import _voice_start, build_parser, main
from freefall.decide.fake import FakeDecider
from freefall.decide.local import LocalDecider

RATE = 16_000
SPEECH = b"\x40\x1f" * (RATE * 3 // 10)
QUIET = b"\0\0" * (RATE * 6 // 10)


async def playback(path, *, realtime=False):
    async for chunk in wav_chunks(path, realtime=False):
        yield chunk
        # Give any speculative transcription task an opportunity to run.
        await asyncio.sleep(0)


def test_wake_word_applies_to_every_utterance(tmp_path, monkeypatch):
    # The filter also rules out copying partial audio that cannot be sent.
    feed = audio.EnergyVAD.feed

    def final_only(vad, pcm, **kwargs):
        events = feed(vad, pcm, **kwargs)
        assert all(event.kind != "speech" for event in events)
        return events

    monkeypatch.setattr(audio.EnergyVAD, "feed", final_only)
    path = tmp_path / "conversation.wav"
    words = [
        "open the calendar for me",
        "I told Freefall to scroll down",
        "Freefalling, open mail",
        "Freefall's new feature",
        "Freefall!",
        "  FREEFALL,  Scroll down.",
        "scroll back up",
        "Free fall type Hello, Jo!",
        "Free-fall: open Notes",
        "Free-fall: open Freefall",
    ]
    audio.write_wav(path, QUIET + (SPEECH + QUIET) * len(words), RATE)
    stt = SimpleNamespace(transcribe=AsyncMock(side_effect=words))
    decider = FakeDecider({"addressed_to_agent": 0.95, "intent_complete": 0.95})
    intents, finals = [], []
    pipe = audio.VoicePipeline(
        stt,
        decider,
        partial_every_s=0,
        require_wake_word=True,
        on_intent=intents.append,
        on_final=finals.append,
    )
    events = asyncio.run(pipe.run(playback(path)))
    assert stt.transcribe.await_count == len(words)
    assert intents == finals == ["Scroll down.", "type Hello, Jo!", "open Notes", "open Freefall"]
    assert [call["text"] for call in decider.calls] == finals
    assert [event.kind for event in events] == ["ignored"] * 5 + ["final", "ignored", "final", "final", "final"]
    assert [event.text for event in events if event.text] == finals


@pytest.mark.parametrize(
    ("decider", "words"),
    [
        (LocalDecider(), "Freefall, see you tomorrow"),
        (LocalDecider(), "Freefall, I like the new app."),
        (LocalDecider(), "Freefall, I like Freefall's new look."),
        (LocalDecider(), "Freefall, I told FREEFALL about Freefall."),
        (LocalDecider(), "Freefall, Freefall!"),
        (LocalDecider(), "Freefall, Freefall, see you tomorrow"),
        (FakeDecider({"addressed_to_agent": 0.1}), "Freefall, open mail"),
        (SimpleNamespace(decide=AsyncMock(return_value=[])), "Freefall, open mail"),
        (SimpleNamespace(decide=AsyncMock(side_effect=RuntimeError("private text"))), "Freefall, open mail"),
        (None, "Freefall, open mail"),
    ],
)
def test_wake_word_alone_cannot_pass_the_address_check(tmp_path, decider, words):
    path = tmp_path / "side-talk.wav"
    audio.write_wav(path, SPEECH, RATE)  # end of file flushes the last utterance
    stt = SimpleNamespace(transcribe=AsyncMock(return_value=words))
    delivered = []
    pipe = audio.VoicePipeline(
        stt,
        decider,
        require_wake_word=True,
        on_intent=delivered.append,
        on_final=delivered.append,
    )
    events = asyncio.run(pipe.run(playback(path)))
    assert not delivered
    assert [(e.kind, e.text) for e in events] == [("ignored", "")]


@pytest.mark.parametrize(
    ("wake", "words", "expected"),
    [
        (True, "Freefall, Free-fall, open Notes.", "open Notes."),
        (True, "Freefall, open Freefall.", "open Freefall."),
        (False, "Freefall, open Notes.", "Freefall, open Notes."),
    ],
)
def test_product_name_in_a_request_survives_the_address_check(tmp_path, wake, words, expected):
    path = tmp_path / "request.wav"
    audio.write_wav(path, SPEECH, RATE)
    intents, finals = [], []
    pipe = audio.VoicePipeline(
        SimpleNamespace(transcribe=AsyncMock(return_value=words)),
        LocalDecider(),
        require_wake_word=wake,
        on_intent=intents.append,
        on_final=finals.append,
    )
    events = asyncio.run(pipe.run(playback(path)))
    assert intents == finals == [expected]
    assert [(e.kind, e.text) for e in events] == [("final", expected)]


def test_silence_never_reaches_transcription(tmp_path):
    path = tmp_path / "silence.wav"
    audio.write_wav(path, QUIET, RATE)
    stt = audio.FakeSTT("Freefall, open mail")
    pipe = audio.VoicePipeline(stt, LocalDecider(), require_wake_word=True)
    assert asyncio.run(pipe.run(playback(path))) == []
    assert stt.calls == 0


def test_wake_word_does_not_keep_transcription_error_details(tmp_path):
    path = tmp_path / "failed.wav"
    audio.write_wav(path, SPEECH + QUIET, RATE)
    stt = SimpleNamespace(transcribe=AsyncMock(side_effect=RuntimeError("private transcript")))
    pipe = audio.VoicePipeline(stt, LocalDecider(), require_wake_word=True)
    events = asyncio.run(pipe.run(playback(path)))
    assert [(e.kind, e.text) for e in events] == [("stt_error", "RuntimeError")]
    assert "private transcript" not in repr(events)


@pytest.mark.parametrize("early", ["on", "off"])
def test_cli_waits_for_an_addressed_final(tmp_path, monkeypatch, early):
    path = tmp_path / "voice.wav"
    audio.write_wav(path, QUIET + (SPEECH * 3 + QUIET) * 2, RATE)
    args = build_parser().parse_args(["run", "--voice-file", str(path), "--require-wake-word"])
    cfg = SimpleNamespace(stt="fake:fixture", partial_every_s=0, stt_early=early)
    used = []
    take = EarlyTranscriber.take

    async def track_early_result(self):
        text = await take(self)
        used.append(self.stats.used)
        return text

    monkeypatch.setattr(EarlyTranscriber, "take", track_early_result)
    stt = SimpleNamespace(name="fake", transcribe=AsyncMock(side_effect=["open mail", "Freefall: open Notes"]))
    monkeypatch.setattr(audio, "make_stt", lambda *_: stt)
    monkeypatch.setattr(audio, "wav_chunks", playback)
    finals, log = [], []
    brain = SimpleNamespace(add_utterance=finals.append)

    async def run():
        task = await _voice_start(args, cfg, LocalDecider(), brain, log.append)
        await brain._voice_task
        return task

    assert asyncio.run(run()) == "open Notes"
    assert used == ([1, 1] if early == "on" else [])
    assert stt.transcribe.await_count == 2
    assert finals == ["open Notes"]
    assert not brain.task_from_partial
    assert "open mail" not in "\n".join(log)


def test_wake_word_requires_explicit_voice_input(capsys):
    assert not build_parser().parse_args(["run", "--voice"]).require_wake_word
    assert main(["run", "--require-wake-word"]) == 2
    assert "--voice" in capsys.readouterr().err
