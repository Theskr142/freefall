import asyncio

import pytest

from freefall.audio import FakeSTT, VoicePipeline

RATE = 16_000
SPEECH = b"\x40\x1f" * (RATE * 90 // 1000)
SILENCE = b"\x00\x00" * (RATE // 2)


class DelayedPartial:
    name = "fixture"

    def __init__(self):
        self.started = asyncio.Event()
        self.resume = asyncio.Event()
        self.cancelled = asyncio.Event()
        self.calls = 0

    async def transcribe(self, pcm, rate):
        self.calls += 1
        if self.calls != 1:
            return "the final verified transcript"
        self.started.set()
        try:
            await self.resume.wait()
            return "an outdated partial transcript"
        except asyncio.CancelledError:
            self.cancelled.set()
            raise


def test_late_partial_cannot_emit_an_intent_after_final():
    async def scenario():
        stt = DelayedPartial()
        intents, finals = [], []

        async def chunks():
            yield SPEECH, RATE
            yield SPEECH, RATE
            await stt.started.wait()
            yield SILENCE, RATE
            stt.resume.set()

        pipeline = VoicePipeline(stt, None, partial_every_s=0, on_intent=intents.append, on_final=finals.append)
        events = await asyncio.wait_for(pipeline.run(chunks()), 3)
        assert finals == intents == ["the final verified transcript"]
        assert [event.kind for event in events] == ["final"]

    asyncio.run(scenario())


def test_input_failure_cancels_pending_partial():
    async def scenario():
        stt = DelayedPartial()

        async def chunks():
            yield SPEECH, RATE
            yield SPEECH, RATE
            await stt.started.wait()
            raise OSError("synthetic input failure")

        pipeline = VoicePipeline(stt, None, partial_every_s=0)
        with pytest.raises(OSError, match="synthetic input failure"):
            await asyncio.wait_for(pipeline.run(chunks()), 3)
        assert stt.cancelled.is_set()

    asyncio.run(scenario())


def test_running_intent_callback_can_receive_final_before_finishing():
    async def scenario():
        stt = DelayedPartial()
        stt.resume.set()
        intent_started = asyncio.Event()
        final_seen = asyncio.Event()
        intent_done = asyncio.Event()

        async def on_intent(_text):
            intent_started.set()
            await final_seen.wait()
            intent_done.set()

        async def chunks():
            yield SPEECH, RATE
            yield SPEECH, RATE
            await intent_started.wait()
            yield SILENCE, RATE

        pipeline = VoicePipeline(
            stt,
            None,
            partial_every_s=0,
            on_intent=on_intent,
            on_final=lambda _text: final_seen.set(),
        )
        await asyncio.wait_for(pipeline.run(chunks()), 3)
        assert intent_done.is_set()

    asyncio.run(scenario())


def test_completed_partial_error_is_not_lost_when_more_audio_arrives():
    async def scenario():
        stt = DelayedPartial()
        stt.resume.set()
        failed = asyncio.Event()

        async def on_intent(_text):
            failed.set()
            raise RuntimeError("intent failed")

        async def chunks():
            yield SPEECH, RATE
            yield SPEECH, RATE
            await failed.wait()
            yield SPEECH, RATE
            yield SILENCE, RATE

        pipeline = VoicePipeline(stt, None, partial_every_s=0, on_intent=on_intent)
        with pytest.raises(RuntimeError, match="intent failed"):
            await asyncio.wait_for(pipeline.run(chunks()), 3)

    asyncio.run(scenario())


async def short_request():
    yield SPEECH, RATE
    yield SILENCE, RATE


def test_final_only_intent_can_wait_for_its_transcript():
    async def scenario():
        seen = asyncio.Event()
        order = []

        async def on_intent(_text):
            order.append("intent")
            await seen.wait()
            order.append("finished")

        def on_final(_text):
            order.append("final")
            seen.set()

        pipeline = VoicePipeline(FakeSTT("scroll"), None, on_intent=on_intent, on_final=on_final)
        await asyncio.wait_for(pipeline.run(short_request()), 2)
        assert order == ["intent", "final", "finished"]

    asyncio.run(scenario())


def test_future_returned_by_final_callback_is_awaited():
    async def scenario():
        failed = asyncio.get_running_loop().create_future()
        failed.set_exception(ValueError("final failed"))
        pipeline = VoicePipeline(FakeSTT("scroll"), None, on_final=lambda _: failed)
        with pytest.raises(ValueError, match="final failed"):
            await pipeline.run(short_request())

    asyncio.run(scenario())


@pytest.mark.parametrize("fail", ["intent", "final"])
@pytest.mark.parametrize("early", [False, True])
def test_callback_failure_cancels_and_drains_the_other_callback(fail, early):
    async def scenario():
        intent_started = asyncio.Event()
        started = asyncio.Event()
        closed = asyncio.Event()

        async def work():
            try:
                started.set()
                await asyncio.Future()
            finally:
                closed.set()

        def blocked(_text):
            return asyncio.create_task(work())

        async def error(_text):
            await started.wait()
            raise RuntimeError("callback failed")

        def on_intent(text):
            intent_started.set()
            return error(text) if fail == "intent" else blocked(text)

        async def chunks():
            yield SPEECH, RATE
            if early:
                yield SPEECH, RATE
                await intent_started.wait()
            yield SILENCE, RATE

        pipeline = VoicePipeline(
            FakeSTT("scroll"),
            None,
            partial_every_s=0,
            min_words_for_intent=1,
            on_intent=on_intent,
            on_final=blocked if fail == "intent" else error,
        )
        with pytest.raises(RuntimeError, match="callback failed"):
            await asyncio.wait_for(pipeline.run(chunks()), 2)
        assert closed.is_set()

    asyncio.run(scenario())
