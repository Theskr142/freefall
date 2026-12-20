"""Keep later speech in the transcript without replacing the first request."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall import audio
from freefall.brain import Brain
from freefall.cli import _voice_start

SPEECH = b"\x40\x1f" * 1440
SILENCE = bytes(16000)
FIRST = "open the calendar for me"
FULL = "open the calendar for me on Wednesday"
NEXT = "scroll down"


@pytest.mark.parametrize(
    "started,final",
    [
        ("complete", FIRST),
        ("partial", FULL),
        ("partial", ""),
        ("fast final", FULL),
    ],
)
def test_follow_up_does_not_replace_the_running_task(monkeypatch, started, final):
    async def run():
        running = asyncio.Event()
        partial = started != "complete"
        transcripts = [FIRST, final, NEXT] if partial else [FIRST, NEXT]
        stt = SimpleNamespace(name="fixture", transcribe=AsyncMock(side_effect=transcripts))

        clock = 0.0
        recognized = asyncio.Event()

        async def chunks(*args, **kwargs):
            nonlocal clock
            yield SPEECH, 16000
            if partial:
                clock = 1.0
                yield SPEECH, 16000
                if started == "fast final":
                    await recognized.wait()
                else:
                    await running.wait()
            yield SILENCE, 16000
            await running.wait()
            yield SPEECH, 16000
            yield SILENCE, 16000

        def output(line):
            if line.startswith("voice intent:"):
                recognized.set()

        # Only the middle of the first sentence is due for an early transcript.
        monkeypatch.setattr(audio.voice, "time", SimpleNamespace(monotonic=lambda: clock, perf_counter=lambda: clock))
        monkeypatch.setattr(audio, "make_stt", lambda *_: stt)
        monkeypatch.setattr(audio, "wav_chunks", chunks)
        args = SimpleNamespace(voice_file="fixture.wav")
        cfg = SimpleNamespace(stt="fake:fixture", partial_every_s=0.5)
        brain = SimpleNamespace(transcript=[], feedback=[], task_from_partial=False)
        brain.add_utterance = lambda text: Brain.add_utterance(brain, text)
        brain.task = await _voice_start(args, cfg, None, brain, output)
        assert brain.task == (FULL if started == "fast final" else FIRST)
        running.set()
        await brain._voice_task
        assert brain.task == (final or FIRST)
        assert brain.transcript == ([final] if final else []) + [NEXT]
        assert not brain.task_from_partial
        assert len(brain.feedback) == (1 if started == "partial" and final else 0)

    asyncio.run(asyncio.wait_for(run(), 3))
