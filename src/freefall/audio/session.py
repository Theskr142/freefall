"""Keep listening while one CLI request owns the desktop."""

from __future__ import annotations

import asyncio
import re
from collections.abc import Awaitable, Callable
from contextlib import aclosing
from sys import platform

import httpx

from ..config import Config, _is_loopback, split_spec
from ..decide import Decider
from ..safety import KillSwitch
from .desktop import desktop_unlocked
from .local_speech import LocalTranscription
from .stt import STT, FakeSTT, missing_key
from .utterance import is_stop
from .voice import stt_failure_reason

MAX_PENDING = 8
IDLE_SECONDS = 600
_DECISION_FAILURE = "voice decision failed. Freefall could not tell if you were addressing it. Check --decider."
_STOP = re.compile(r"(?:free[ -]?fall[\s,.:;!?–—]+)?stop(?: listening)?[.!?]*", re.IGNORECASE)


def continuous_source_error(args, cfg: Config) -> str | None:
    """Check before the live prompt and capture, and for direct session callers."""
    if args.voice_file is not None:
        if args.live:
            return "--voice-file --continuous is dry-run only. Remove --live or use --voice."
        if not str(args.voice_file).strip():
            return "--voice-file needs a WAV file path"
    elif platform.startswith("linux"):
        return "Continuous microphone input is not supported on Linux yet."
    if split_spec(cfg.stt)[0] == "off":
        return "Continuous speech-to-text is off. Choose a speech model with --stt before starting voice input."
    return None


def _cloud_notice(stt: STT) -> str:
    # Vendors can be pointed at a local server, or a compatible server elsewhere.
    if isinstance(stt, (FakeSTT, LocalTranscription)):
        return ""
    try:
        if _is_loopback(httpx.URL(getattr(stt, "base_url", None) or "").host):
            return ""
    except httpx.InvalidURL:
        pass
    return " Every utterance is sent to cloud speech-to-text before the address check."


async def run_continuous(
    args,
    cfg: Config,
    decider: Decider,
    switch: KillSwitch,
    run_request: Callable[[str], Awaitable[bool]],
    out: Callable[[str], None],
    *,
    release_input: Callable[[], object] | None = None,
) -> int:
    from . import VoicePipeline, make_stt, mic_chunks, wav_chunks

    if error := continuous_source_error(args, cfg):
        out(error)
        return 2

    loop = asyncio.get_running_loop()
    pending: asyncio.Queue[str | None] = asyncio.Queue(maxsize=MAX_PENDING)
    last_request = loop.time()
    stop_code = 1

    def ready() -> bool:
        if not switch.stopped:
            if loop.time() - last_request >= IDLE_SECONDS:
                switch.trigger("voice session idle")
            elif not args.voice_file and not desktop_unlocked():
                switch.trigger("desktop locked or unavailable")
        return not switch.stopped

    if not ready():
        out(f"voice stopped: {switch.reason}")
        return 1
    try:
        stt = make_stt(cfg.stt, cfg)
    except Exception as exc:
        out(f"voice input unavailable: {exc}")
        return 2
    if missing_key(stt):
        out(
            f"No key for speech to text {stt.name}, so nothing was recorded. Pick another --stt or run freefall doctor."
        )
        return 2

    class SessionSTT:
        name = stt.name

        async def transcribe(self, pcm: bytes, rate: int) -> str:
            nonlocal stop_code
            if not ready():
                return ""
            try:
                text = (await stt.transcribe(pcm, rate)).strip()
            except Exception as exc:
                stop_code = 3
                switch.trigger(f"speech-to-text failed ({stt_failure_reason(exc)})")
                return ""
            # Stop bypasses both the queue and the address check, even if full.
            if is_stop(text) or _STOP.fullmatch(text):
                switch.trigger("spoken stop")
            return text if ready() else ""

    def enqueue(text: str) -> None:
        nonlocal last_request
        if not ready():
            return
        if pending.full():
            out("voice queue full, newest request ignored")
            return
        pending.put_nowait(text)
        last_request = loop.time()
        out(f"voice request queued ({pending.qsize()} waiting)")

    # Only a completed request may pass the address check. An actionable
    # partial could otherwise cause an unrelated final to skip that check.
    pipe = VoicePipeline(SessionSTT(), decider, partial_every_s=float("inf"), on_final=enqueue)
    if getattr(args, "require_wake_word", False):
        if not hasattr(pipe, "require_wake_word"):
            out("Voice input cannot start because the wake word filter is unavailable.")
            return 2
        pipe.require_wake_word = True
        out('Start each request with "Freefall". The check happens after transcription.')
    source_name = "WAV file" if args.voice_file else "microphone"
    out(
        f'LISTENING continuously ({source_name} -> {stt.name}).{_cloud_notice(stt)} Say "stop" or press Ctrl+C to stop.'
    )
    source = wav_chunks(args.voice_file, realtime=True) if args.voice_file else mic_chunks()

    async def chunks():
        warned = False
        async for pcm, rate in source:
            if switch.stopped:
                return
            yield pcm, rate
            if switch.stopped:
                return
            if pipe.events:
                # A microphone has no clean EOF. Report a failed decision once and keep listening.
                if not args.voice_file and pipe.had_final_decision_failure and not warned:
                    out(_DECISION_FAILURE)
                    warned = True
                elif pipe.events[-1].kind == "ignored":
                    out("voice ignored")
                pipe.events.clear()  # Do not retain a session-long transcript.
                await asyncio.sleep(0)  # Give the worker a turn even with buffered audio.
        if not args.voice_file:
            raise RuntimeError("microphone stream ended")

    async def listen() -> None:
        nonlocal stop_code
        try:
            async with aclosing(source):
                await pipe.run(chunks())
            await pending.put(None)  # Only a clean file ending drains waiting work.
        except asyncio.CancelledError:
            if not switch.stopped:
                stop_code = 2
                switch.trigger("voice input cancelled")
            raise
        except Exception as exc:
            stop_code = 2
            switch.trigger(f"voice input failed: {exc}")

    async def execute() -> int:
        completed = 0
        while (text := await pending.get()) is not None:
            if not ready() or not await run_request(text) or switch.stopped:
                return 1
            completed += 1
        if not completed:
            if pipe.had_final_decision_failure:
                out(_DECISION_FAILURE)
                return 3
            out("no utterance addressed to the agent; nothing to do")
        return 0 if completed else 1

    listener = asyncio.create_task(listen())
    worker = asyncio.create_task(execute())
    try:
        # A silent source or stalled planner may never produce another event.
        while ready():
            if worker.done():
                if worker.cancelled():
                    out("voice task cancelled")
                    return 1
                return worker.result()
            await asyncio.wait({worker}, timeout=0.05)
        out(f"voice stopped: {switch.reason}")
        return stop_code
    except TimeoutError:
        out("voice task exceeded its time limit")
        return 1
    finally:
        # A provider may finish successfully while handling cancellation.
        # Latch stop before it can pick up any more work.
        if not listener.done() or not worker.done():
            switch.trigger("voice session closed")
        if not worker.done() and release_input is not None:
            release_input()
        listener.cancel()
        worker.cancel()
        await asyncio.gather(listener, worker, return_exceptions=True)
        out("voice listening off")
