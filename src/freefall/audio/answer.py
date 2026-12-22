"""A spoken answer to one question ("Send this to Sarah?").

  question_kind(summary, reason)  what the question is about, which decides
                                  what a spoken yes has to say
  spoken_answer(text, kind)       "stop", "no", "yes", or "" when it is not
                                  clearly one of them for this question
  AnswerEar                       finds the answer in the microphone's sound

In doubt it is not an answer: the question stays open until it is answered or
runs out. Ideas from giampaolocasolla (#260), hosamhasan2411998-spec (#2132),
begosch (#1658) and anilreddykota (#2502).
"""

from __future__ import annotations

import asyncio
import re
from collections.abc import Awaitable, Callable

from ..safety.order import is_message_app
from .utterance import _norm, clean_transcript, is_stop
from .vad import EnergyVAD

# Longer than this is talk, not an answer: it is not even written down.
MAX_ANSWER_S = 6.0
# An answer starts after this much quiet, so the end of a sentence that was
# already under way is not one.
QUIET_BEFORE_S = 0.3
# A yes counts once nobody has spoken for this long after it ("yes ... no, wait").
QUIET_AFTER_YES_S = 1.0

_NO = re.compile(r"^(?:no|nope|don't|do not|nee|nein|non|nao)\b[\s'-]*")
_YES = {"yes", "yes please", "yes do it", "yes go ahead", "yes send it", "go ahead"}
# A cut-off sentence, a question, or a part the transcript puts in brackets.
_UNSURE = re.compile(r"[\[\](){}<>*?♪♫…]|\.\.\.")

# Kinds whose yes has to say what it does, found by a word in the question.
_SERIOUS = (
    ("delete", re.compile(r"\b(?:delet\w*|remov\w*|eras\w*|trash|discard\w*|uninstall\w*|format)\b")),
    ("pay", re.compile(r"\b(?:pay\w*|buy|purchas\w*|order|checkout|check out|subscrib\w*|transfer)\b|[$€£¥]")),
    ("password", re.compile(r"\b(?:password|passcode|passphrase|pin)\b")),
    ("close", re.compile(r"\b(?:clos\w*|quit\w*|exit|don't save)\b")),
)
_SAYS = {
    "delete": r"(?:delete|remove)(?: (?:it|that|this))?",
    "pay": r"(?:pay|buy|order)(?: (?:it|that|this))?",
    "password": r"(?:type|enter|use) (?:the|my) password",
    "close": r"(?:close|quit)(?: (?:it|that|this))?",
    "send key": r"send(?: (?:it|that|this))?",
}
_SAYS = {kind: re.compile(rf"^yes (?:please )?{what}(?: please)?$") for kind, what in _SAYS.items()}
# "Send" in one of these moves money, so not even the longer yes is enough.
_MONEY_APP = re.compile(r"\b(?:\w*bank\w*|wallet|cash\w*|paypal|venmo|zelle|crypto\w*)\b")
# The one thing a bare yes is enough for: a numbered button with this name.
_SEND = re.compile(r'^(?:press|click) #\d+ \(button "(?:send|send message|send email|send reply|reply|post)"\)$', re.I)

# Told to the person after a yes that was not enough. Nothing in it, whole or
# in pieces, is an answer.
HINTS = {
    "delete": "To do this, say yes and then delete it.",
    "pay": "To do this, say yes and then pay it.",
    "password": "To do this, say yes and then type my password.",
    "close": "To do this, say yes and then close it.",
    "send key": "To do this, say yes and then send it.",
    "other": "This one needs a typed yes.",
}


def question_kind(summary: str, reason: str = "", *, box: str | None = None, app: str = "") -> str:
    """ "send" for a plain send, a serious kind that needs its word, else "other":
    another language, no name, an unknown word or two kinds at once ("Delete
    card and pay") is never taken for a send. A bare yes sends only in a known
    chat or mail `app`; elsewhere Send may post, order or submit something.
    `box`: for a line that is not a press or a click, the name of what it goes
    to; the line's own words, such as the text it types, say nothing here."""
    text = _norm(f"{summary if box is None else box} {reason}")
    kinds = [kind for kind, found in _SERIOUS if found.search(text)]
    if box is not None:
        return "password" if kinds == ["password"] else "other"
    if kinds:
        return kinds[0] if len(kinds) == 1 else "other"
    if _SEND.match(summary):
        if is_message_app(app):
            return "send"
        return "other" if _MONEY_APP.search(_norm(app)) else "send key"
    # The gate knows this key sends in the app (Enter in a chat).
    return "send key" if reason.startswith("sends: ") else "other"


def spoken_answer(text: str, kind: str = "send") -> str:
    said = clean_transcript(text)
    s = _norm(said)
    if is_stop(said):
        return "stop"
    if no := _NO.match(s):
        return "stop" if is_stop(s[no.end() :]) else "no"
    if _UNSURE.search(text):
        return ""
    if kind == "send":
        return "yes" if s in _YES else ""
    return "yes" if kind in _SAYS and _SAYS[kind].match(s) else ""


class AnswerEar:
    """Listens for the answer to one question. `transcribe` must run on this
    computer. Fed from the moment the client says its microphone is open for it."""

    def __init__(self, transcribe: Callable[[bytes], Awaitable[str]], kind: str, rate: int = 24000):
        self.transcribe, self.kind, self.rate = transcribe, kind, rate
        self.vad = EnergyVAD(rate=rate)
        self.heard = 0  # samples so far
        self.quiet = 0  # samples of quiet, in one piece, before what comes next
        self.pieces = 0  # things said, also those that are no answer
        self.whole = False  # the current one began after a quiet moment
        self.said: list[tuple[int, int, bytes]] = []  # (which piece, where it ended, its sound)
        self.deciding = False  # a piece is written down, or its last word waited for
        self.fed = asyncio.Event()

    def feed(self, pcm: bytes) -> None:
        self.heard += len(pcm) // 2
        begun = self.vad._voiced_samples
        events = self.vad.feed(pcm, emit_speech=False)
        if not events and not self.vad._active and not self.vad._voiced_samples:
            # A sound too short to be a piece still ends the quiet before it.
            self.quiet = (0 if begun else self.quiet) + len(pcm) // 2
        for event in events:
            if event.kind == "start":
                self.pieces += 1
                self.whole = self.quiet >= QUIET_BEFORE_S * self.rate
            elif event.kind == "end":
                if self.whole and len(event.pcm) <= MAX_ANSWER_S * self.rate * 2:
                    self.said.append((self.pieces, self.heard, event.pcm))
                # Nothing after a cut at the VAD's longest utterance.
                self.quiet = self.vad._silent_samples
        self.fed.set()

    @property
    def begun(self) -> bool:
        """A sound has begun that may still turn out to be a word."""
        return bool(self.vad._voiced_samples and not self.vad._active)

    @property
    def busy(self) -> bool:
        """What was said may still turn out to be the answer."""
        return bool(self.said or self.deciding or self.vad._active or self.begun)

    async def answer(self) -> str:
        """ "yes", "no", "stop", or "hint" for a yes that does not say enough."""
        while True:
            self.deciding = False
            while not self.said:
                await self._more()
            self.deciding = True
            piece, end, pcm = self.said.pop(0)
            text = await self.transcribe(pcm)
            answer = spoken_answer(text, self.kind)
            if answer in ("no", "stop"):
                return answer
            if not answer and self.kind != "send" and _norm(clean_transcript(text)).startswith(("yes", "go ahead")):
                answer = "hint"
            if answer and await self._last_word(piece, end):
                return answer

    async def _last_word(self, piece: int, end: int) -> bool:
        # A sound that has just begun may be a "no": wait until it is a piece or gone.
        while self.pieces == piece and (self.heard - end < QUIET_AFTER_YES_S * self.rate or self.begun):
            await self._more()
        return self.pieces == piece

    async def _more(self) -> None:
        self.fed.clear()
        await self.fed.wait()
