"""A spoken answer to one question ("Send this to Sarah?").

  names(question)          what a yes must name for this question, or ""
  spoken_answer(text, w)   "stop", "no", "yes", or "" when it is not clearly one
  AnswerEar                finds what was said in the microphone's sound and
                           writes it down, only while its question is open

Whole sentences only, so a yes inside other talk never counts, and in doubt it
is not an answer: the question stays open until it is answered or runs out.
Ideas from giampaolocasolla (#260), hosamhasan2411998-spec (#2132), begosch
(#1658) and anilreddykota (#2502).
"""

from __future__ import annotations

import asyncio
import re
from collections.abc import Awaitable, Callable

from .utterance import _norm, clean_transcript, is_stop
from .vad import EnergyVAD

# Longer than this is talk, not an answer: it is not even written down.
MAX_ANSWER_S = 6.0

_NO = re.compile(r"^(?:no|nope|don't|do not|nee|nein|non|nao)\b[\s'-]*")
_YES = {"yes", "yes please", "yes do it", "yes go ahead", "yes send it", "go ahead"}
# What cannot be taken back: a bare yes is not enough, it has to say the word.
_SERIOUS = (
    ("delete", re.compile(r"\b(?:delet\w*|remov\w*|eras\w*|trash|discard\w*|uninstall\w*|format)\b")),
    ("pay", re.compile(r"\b(?:pay\w*|buy|purchas\w*|order|checkout|check out|subscrib\w*|transfer)\b")),
    ("password", re.compile(r"\b(?:password|passcode|passphrase|pin)\b")),
    ("close", re.compile(r"\b(?:clos\w*|quit\w*|exit)\b")),
)
_SAYS = {
    "delete": re.compile(r"^yes (?:please )?(?:delete|remove)(?: (?:it|that|this))?(?: please)?$"),
    "pay": re.compile(r"^yes (?:please )?(?:pay|buy|order)(?: (?:it|that|this))?(?: please)?$"),
    "password": re.compile(r"^yes (?:please )?(?:type|enter|use) (?:the|my) password(?: please)?$"),
    "close": re.compile(r"^yes (?:please )?(?:close|quit)(?: (?:it|that|this))?(?: please)?$"),
}
# What to say for each, told to the person after a bare yes.
SAY = {"delete": "yes, delete it", "pay": "yes, pay it", "password": "yes, type my password", "close": "yes, close it"}


def names(question: str) -> str:
    text = _norm(question)
    return next((word for word, found in _SERIOUS if found.search(text)), "")


def spoken_answer(text: str, word: str = "") -> str:
    said = clean_transcript(text)
    s = _norm(said)
    if is_stop(said):
        return "stop"
    if no := _NO.match(s):
        return "stop" if is_stop(s[no.end() :]) else "no"
    if said.endswith(("?", "...", "…")):
        return ""  # a question or a sentence that broke off
    if word:
        return "yes" if _SAYS[word].match(s) else ""
    return "yes" if s in _YES else ""


class AnswerEar:
    """Listens for one question. `transcribe` must run on this computer; `heard`
    gets each thing said and returns True once the question is answered."""

    def __init__(
        self,
        transcribe: Callable[[bytes], Awaitable[str]],
        heard: Callable[[str], Awaitable[bool]],
        rate: int = 24000,
    ):
        self.transcribe, self.heard, self.rate = transcribe, heard, rate
        self.vad = EnergyVAD(rate=rate)
        self.said: asyncio.Queue[bytes] = asyncio.Queue()
        self.task = asyncio.create_task(self._run())

    def feed(self, pcm: bytes) -> None:
        for event in self.vad.feed(pcm, emit_speech=False):
            if event.kind == "end" and len(event.pcm) <= MAX_ANSWER_S * self.rate * 2:
                self.said.put_nowait(event.pcm)

    def close(self) -> None:
        self.task.cancel()

    async def _run(self) -> None:
        # One at a time, in the order they were said.
        while not await self.heard(await self.transcribe(await self.said.get())):
            pass
