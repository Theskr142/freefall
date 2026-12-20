"""The CLI only consumes accepted intents and final transcripts."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall import audio, cli
from freefall.audio import local_speech
from freefall.audio.voice import TranscriptionFailed
from freefall.decide.fake import FakeDecider
from freefall.decide.local import LocalDecider

SPEECH = b"\x40\x1f" * 1440
END = bytes(16000)
FINAL = "open the notes application"
EARLY = "open the current folder"


async def _listen(monkeypatch, decider, stt, *, voice_file=True, utterances=1, expect_early=False):
    intent = asyncio.Event()

    def output(line):
        if line.startswith("voice intent:"):
            intent.set()

    async def chunks(*args, **kwargs):
        yield END, 16_000
        for _ in range(utterances):
            yield SPEECH, 16_000
            for _ in range(4):
                yield SPEECH, 16_000
                await asyncio.sleep(0)
            if expect_early:
                await asyncio.wait_for(intent.wait(), 2)
            yield END, 16_000

    monkeypatch.setattr(audio, "make_stt", lambda *args: stt)
    monkeypatch.setattr(audio, "wav_chunks" if voice_file else "mic_chunks", chunks)
    brain = SimpleNamespace(add_utterance=stt.finals.append)
    args = SimpleNamespace(voice_file="offline.wav" if voice_file else None)
    cfg = SimpleNamespace(stt=stt.name, partial_every_s=0)
    try:
        return await cli._voice_start(args, cfg, decider, brain, output)
    finally:
        await brain._voice_task


class Recognizer:
    name = "test"

    def __init__(self, text):
        self.text = text
        self.buffers = []
        self.finals = []

    async def transcribe(self, pcm, rate):
        self.buffers.append(pcm)
        return self.text if pcm.endswith(END) else EARLY


@pytest.mark.parametrize("voice_file", [True, False])
@pytest.mark.parametrize(
    ("text", "expected"),
    [(FINAL, FINAL), ("nice weather today", None)],
    ids=["request", "background"],
)
def test_local_cli_only_transcribes_the_complete_utterance(monkeypatch, voice_file, text, expected):
    stt = Recognizer(text)
    assert asyncio.run(_listen(monkeypatch, LocalDecider(), stt, voice_file=voice_file)) == expected
    assert stt.buffers == [END + SPEECH * 5 + END]
    assert stt.finals == ([FINAL] if expected else [])


def test_offline_decider_cannot_accept_a_partial_at_the_cli_threshold():
    pipe = audio.VoicePipeline(Recognizer(FINAL), LocalDecider())
    probability, _ = asyncio.run(pipe._addressed(EARLY, partial=True))
    assert probability == 0.5 < pipe.act_threshold


def test_an_early_decider_still_receives_partials(monkeypatch):
    stt = Recognizer(FINAL)
    decider = FakeDecider({"addressed_to_agent": 1.0, "intent_complete": 1.0})
    assert asyncio.run(_listen(monkeypatch, decider, stt, expect_early=True)) == EARLY
    assert stt.buffers[0] == END + SPEECH * 2
    assert stt.finals == [FINAL]


@pytest.mark.parametrize("utterances", [0, 2])
def test_local_recognizer_warms_once_on_speech(monkeypatch, utterances):
    stt = local_speech.LocalTranscription("parakeet:v3")
    stt.finals = []
    warm = AsyncMock()
    monkeypatch.setattr(stt, "warm", warm)

    async def transcribe(pcm, rate):
        warm.assert_awaited_once_with()
        return FINAL

    monkeypatch.setattr(stt, "transcribe", transcribe)
    asyncio.run(_listen(monkeypatch, LocalDecider(), stt, utterances=utterances))
    assert stt.finals == [FINAL] * utterances
    assert warm.await_count == int(utterances > 0)


@pytest.mark.parametrize("recover", [True, False])
def test_failed_warmup_leaves_the_final_transcription_in_charge(monkeypatch, recover):
    stt = local_speech.LocalTranscription("parakeet:v3")
    stt.finals = []
    warm = AsyncMock(side_effect=OSError("background failure"))
    transcribe = AsyncMock(return_value=FINAL, side_effect=None if recover else ValueError("model unavailable"))
    monkeypatch.setattr(stt, "warm", warm)
    monkeypatch.setattr(stt, "transcribe", transcribe)
    if recover:
        assert asyncio.run(_listen(monkeypatch, LocalDecider(), stt)) == FINAL
    else:
        with pytest.raises(TranscriptionFailed, match="ValueError"):
            asyncio.run(_listen(monkeypatch, LocalDecider(), stt))
    warm.assert_awaited_once_with()
    # The current early-STT path retries the complete utterance when its first
    # attempt fails, so the final transcription still owns the error.
    assert transcribe.await_count == (1 if recover else 2)


def test_cancelling_the_pipeline_stops_the_background_warmup():
    async def scenario():
        started = asyncio.Event()
        stopped = asyncio.Event()

        async def warm():
            try:
                started.set()
                await asyncio.Future()
            finally:
                stopped.set()

        async def chunks():
            yield SPEECH, 16_000
            await asyncio.Future()

        pipe = audio.VoicePipeline(Recognizer(FINAL), LocalDecider(), warm_stt=warm)
        task = asyncio.create_task(pipe.run(chunks()))
        await asyncio.wait_for(started.wait(), 2)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        assert stopped.is_set()

    asyncio.run(scenario())
