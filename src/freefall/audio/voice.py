"""Voice pipeline: audio chunks -> VAD -> partial + final STT ->
`addressed_to_agent` decision -> utterance callbacks.

Acting before the utterance ends: while speech is ongoing we transcribe the
audio so far every `partial_every_s`. When a partial is judged both complete
and addressed to the agent with each probability >= `act_threshold`,
`on_intent(partial)` fires. The final transcript is delivered later through
`on_final` so the brain can correct course.
"""

from __future__ import annotations

import asyncio
import re
import time
from dataclasses import dataclass, field
from inspect import isawaitable
from typing import AsyncIterator, Awaitable, Callable

from ..decide import base as dq
from ..decide.base import Decider
from ..decide.structured import number as decision_number
from .early import EarlyTranscriber
from .local_speech import EngineCannotStart
from .stt import STT
from .utterance import clean_transcript
from .vad import EnergyVAD

# Recognizers can split or hyphenate the name. Strip repeated calls together.
_WAKE_PREFIX = re.compile(r"^(?:free[ -]?fall(?:[\s,.:;!?–—]+|$))+", re.IGNORECASE)

INTENT_COMPLETE = dq.Question(
    name="intent_complete",
    kind="predicate",
    instructions=(
        "This is a partial live transcript; the speaker may still be talking. Does it "
        "already contain a complete, actionable request (what to do and on what), so an "
        "assistant could start acting now without waiting for the rest?"
    ),
)


@dataclass
class VoiceEvent:
    kind: str  # partial | intent | final | ignored | stt_error
    text: str
    t: float  # seconds since pipeline start
    probability: float | None = None
    stt_ms: float = 0.0
    decide_ms: float = 0.0


class TranscriptionFailed(RuntimeError):
    """Speech was heard but could not be transcribed: not the same as silence
    or speech meant for someone else (public issue #166)."""


class VoiceDecisionFailed(RuntimeError):
    """The decider could not judge a final transcript and no request was accepted."""


def stt_failure_reason(exc: BaseException) -> str:
    """A short reason for a failed transcription: a status code or the kind of
    failure, never the provider's response text. A model on this computer that
    cannot start has its whole message, which is written for the user."""
    import httpx

    if isinstance(exc, EngineCannotStart):
        return str(exc)
    if isinstance(exc, httpx.TimeoutException):
        return "timed out"
    if isinstance(exc, httpx.ConnectError):
        return "no server answered"
    if isinstance(exc, httpx.TransportError):
        return "network error"
    text = str(exc)
    if m := re.search(r"\bHTTP (\d{3})\b", text):
        return f"HTTP {m.group(1)}"
    if "no API key" in text:
        return "no API key"
    return type(exc).__name__


@dataclass
class VoicePipeline:
    stt: STT
    decider: Decider | None
    partial_every_s: float = 1.0
    act_threshold: float = 0.7
    min_words_for_intent: int = 4
    # Transcribe the final in the VAD's hangover pause (audio/early.py).
    early: bool = False
    events: list[VoiceEvent] = field(default_factory=list)
    _fired: bool = field(default=False, init=False, repr=False, compare=False)
    # Reasons of the final transcriptions that failed (stt_failure_reason).
    stt_failures: list[str] = field(default_factory=list)
    had_final_decision_failure: bool = field(default=False, init=False)
    # Optional best-effort model load on the first speech in each run.
    warm_stt: Callable[[], Awaitable[None]] | None = field(default=None, kw_only=True)
    on_intent: Callable[[str], Awaitable[None] | None] | None = None
    on_final: Callable[[str], Awaitable[None] | None] | None = None
    require_wake_word: bool = False

    async def _addressed(self, text: str, partial: bool = False) -> tuple[float | None, float]:
        """P(addressed to agent). For partials, batch `intent_complete` in the
        same call and return the smaller of the two probabilities, so we only
        act early once the request itself is already clear."""
        if self.decider is None:
            return 1.0, 0.0
        if self.require_wake_word:
            from ..decide.local import LocalDecider

            # The local heuristic counts any mention of Freefall as a request.
            # Mask it only for this check, keeping the actual command intact.
            if isinstance(self.decider, LocalDecider):
                text = re.sub(r"\bfreefall\b", "the app", text, flags=re.IGNORECASE)
        questions = [dq.addressed_to_agent()]
        if partial:
            questions.append(INTENT_COMPLETE)
        expected = {(q.name, q.kind) for q in questions}
        t0 = time.perf_counter()
        try:
            async with asyncio.timeout(5.0):
                answers = await self.decider.decide(questions, text=text)
            # An early intent skips the final address check. Require every judgment exactly once.
            received = {(a.name, a.kind) for a in answers}
            probability = None
            if len(answers) == len(expected) and received == expected:
                probability = min(decision_number(a.probability) for a in answers)
        except Exception:
            probability = None
        return probability, (time.perf_counter() - t0) * 1000

    async def _emit(self, cb, text: str) -> None:
        if cb is None:
            return
        r = cb(text)
        if isawaitable(r):
            await r

    async def _emit_final(self, text: str) -> None:
        intent = None
        if not self._fired:
            self._fired = True
            if self.on_intent is not None:
                intent = self.on_intent(text)
        if not isawaitable(intent):
            await self._emit(self.on_final, text)
            return

        # Short requests can reach both callbacks at once. Start the intent
        # first, but allow its handler to wait for the final transcript.
        callbacks = (asyncio.ensure_future(intent), asyncio.create_task(self._emit(self.on_final, text)))
        try:
            await asyncio.gather(*callbacks)
        finally:
            for callback in callbacks:
                callback.cancel()
            await asyncio.gather(*callbacks, return_exceptions=True)

    async def run(self, chunks: AsyncIterator[tuple[bytes, int]]) -> list[VoiceEvent]:
        start = time.monotonic()
        vad: EnergyVAD | None = None
        last_partial = 0.0
        self.had_final_decision_failure = False
        self._fired = False
        pending: asyncio.Task | None = None
        pending_fired = False
        accept_partials = False
        warmup: asyncio.Future | None = None
        early: EarlyTranscriber | None = None

        async def partial(pcm: bytes, rate: int) -> None:
            nonlocal pending_fired
            t0 = time.perf_counter()
            try:
                text = clean_transcript(await self.stt.transcribe(pcm, rate))
            except Exception:
                return
            if not accept_partials:
                return
            stt_ms = (time.perf_counter() - t0) * 1000
            ev = VoiceEvent("partial", text, time.monotonic() - start, stt_ms=stt_ms)
            self.events.append(ev)
            if self._fired or len(text.split()) < self.min_words_for_intent:
                return
            p, dms = await self._addressed(text, partial=True)
            if accept_partials and p is not None and p >= self.act_threshold and not self._fired:
                self._fired = True
                pending_fired = True
                self.events.append(VoiceEvent("intent", text, time.monotonic() - start, p, stt_ms, dms))
                await self._emit(self.on_intent, text)

        async def finish_utterance(pcm: bytes, rate: int) -> None:
            nonlocal pending, accept_partials, early
            # A recognizer or decider may still return a result when cancelled.
            accept_partials = False
            # Stop unpublished partials. An intent callback that already
            # started may need the final transcript before it can return.
            if pending is not None and not pending_fired:
                if pending.done():
                    await pending
                else:
                    pending.cancel()
                    await asyncio.gather(pending, return_exceptions=True)
                pending = None
            current, early = early, None
            if pending is None:
                await self._final(pcm, rate, start, current)
            else:
                # An early intent can outlive the final. A failed intent must
                # still interrupt a blocked final callback, and vice versa.
                final = asyncio.create_task(self._final(pcm, rate, start, current))
                try:
                    await asyncio.wait((pending, final), return_when=asyncio.FIRST_COMPLETED)
                    if pending.done():
                        await pending
                        pending = None
                    await final
                finally:
                    final.cancel()
                    await asyncio.gather(final, return_exceptions=True)
            self._fired = False

        try:
            async for pcm, rate in chunks:
                # A published intent can outlive its utterance. Surface its
                # failure even on a silent chunk, before replacing the task.
                if pending_fired and pending is not None and pending.done():
                    await pending
                    pending = None
                if vad is None:
                    vad = EnergyVAD(rate=rate)
                # Copy the utterance so far only when we can submit it.
                # A partial can still gain or lose the wake word.
                partial_due = (
                    not self.require_wake_word
                    and accept_partials
                    and (pending is None or pending.done())
                    and time.monotonic() - last_partial >= self.partial_every_s
                )
                fed = False
                for ev in vad.feed(pcm, emit_speech=partial_due):
                    if ev.kind == "start":
                        if self.early:
                            # Starts from the floor the VAD has learned, so a
                            # fan heard before the request is not taken for voice.
                            early = EarlyTranscriber(self.stt, rate, noise_db=vad.noise_db)
                        if self.warm_stt is not None and warmup is None:
                            warmup = asyncio.ensure_future(self.warm_stt())
                        fed = True  # this chunk is the VAD's pre-roll, not the pause
                        accept_partials = True
                        last_partial = time.monotonic()
                        self._fired = False
                    elif ev.kind == "speech":
                        if early is not None and not fed:
                            early.feed(pcm, ev.pcm)
                            fed = True
                        last_partial = time.monotonic()
                        pending_fired = False
                        pending = asyncio.create_task(partial(ev.pcm, rate))
                    elif ev.kind == "end":
                        if early is not None and not fed:
                            early.feed(pcm, ev.pcm)
                            fed = True
                        await finish_utterance(ev.pcm, rate)
                if early is not None and not fed:
                    # No speech snapshot this chunk (none is copied between
                    # partials): the early run copies the utterance only when
                    # it starts.
                    early.feed(pcm, vad.utterance)
            if vad is not None:
                for ev in vad.flush():
                    await finish_utterance(ev.pcm, rate)
            if pending is not None:
                await pending
            return self.events
        finally:
            accept_partials = False
            # Only the final transcription reports a load failure to the caller.
            for task in (pending, warmup):
                if task is not None:
                    task.cancel()
                    await asyncio.gather(task, return_exceptions=True)
            if early is not None:
                early.cancel()

    async def _final(self, pcm: bytes, rate: int, start: float, early: EarlyTranscriber | None = None) -> None:
        t0 = time.perf_counter()
        try:
            text = await early.take() if early is not None else None
            if text is None:
                text = await self.stt.transcribe(pcm, rate)
            text = clean_transcript(text)
        except EngineCannotStart:
            # Earlier loads failed too, so more speech would only be lost.
            # End the run with the reason instead of listening on.
            raise
        except Exception as exc:
            reason = stt_failure_reason(exc)
            self.stt_failures.append(reason)
            self.events.append(VoiceEvent("stt_error", reason, time.monotonic() - start))
            return
        stt_ms = (time.perf_counter() - t0) * 1000
        if not text:
            return
        if self.require_wake_word:
            # Ask about the request without the prefix, and never log side talk.
            text, matched = _WAKE_PREFIX.subn("", text.strip(), count=1)
            if not matched or not text or self.decider is None:
                self.events.append(VoiceEvent("ignored", "", time.monotonic() - start, stt_ms=stt_ms))
                return
        fired = self._fired
        p, dms = (1.0, 0.0) if fired else await self._addressed(text)
        # p is None only when a configured decider failed or gave no answer:
        # fail closed, so speech nobody judged as addressed never starts a task.
        if p is None:
            self.had_final_decision_failure = True
        kind = "final" if (p is not None and p >= 0.5) else "ignored"
        logged = "" if self.require_wake_word and kind == "ignored" else text
        self.events.append(VoiceEvent(kind, logged, time.monotonic() - start, p, stt_ms, dms))
        if kind == "final":
            await self._emit_final(text)
