"""Provider contract shared by every model adapter.

A provider streams plain text. The brain parses complete command lines out of
that text while the model is still writing, so adapters must yield text
deltas as soon as they arrive and never buffer the whole reply.

Adapter conventions (all providers, including the OpenAI ones):

- Module exposes `create(model: str, config) -> Provider`. `config` is an
  `freefall.config.Config`; use `config.api_key(vendor)` and
  `config.base_url(vendor)` instead of reading env vars directly.
- Set `self.timing` (a `StreamTiming`) at the start of every `stream()` call so
  the brain can split transport time from inference time. Optional: the brain
  falls back to first-token time if it is missing.
- Use httpx directly. No vendor SDKs.
- Never log or raise with the API key in the message.
- An adapter that can see the same text twice (a retried turn, a reconnect
  that resends, a tool call delivered again) yields `Delta`s: text with its
  position in the reply and the attempt it belongs to. The brain then runs
  each line once (`brain/stream_guard.py`). Plain `str` deltas are taken as
  they come.
"""

from __future__ import annotations

import math
import re
import time
from dataclasses import dataclass, field
from typing import AsyncIterator, Protocol, Sequence, runtime_checkable

from ..types import Frame, Message, ToolSpec

__all__ = [
    "Frame",
    "Message",
    "ToolSpec",
    "Provider",
    "StreamTiming",
    "ProviderError",
    "Delta",
]


class Delta(str):
    """A text delta that says where it belongs: `offset` is its position in
    the reply's text for this `attempt`. A provider that starts the reply over
    (a retried turn, a reconnect that resends) counts `attempt` up and starts
    again at offset 0. The text is the str itself."""

    offset: int
    attempt: int

    def __new__(cls, text: str, offset: int, attempt: int = 0) -> Delta:
        d = super().__new__(cls, text)
        d.offset = offset
        d.attempt = attempt
        return d


class ProviderError(RuntimeError):
    """Raised for HTTP or protocol errors. The message is scrubbed of
    configured keys and token shapes (`freefall.redact`) as a backstop;
    adapters should still never put a key in it."""

    def __init__(
        self,
        *args: object,
        status: int | None = None,
        retry_after: float | None = None,
        code: object = None,
        in_stream: bool = False,
    ) -> None:
        from ..redact import redact

        super().__init__(*(redact(a) if isinstance(a, str) else a for a in args))
        # The HTTP status of the reply that failed, and its Retry-After in
        # seconds, when there was one (blip_delay and next_step read them).
        self.status = status
        self.retry_after = retry_after
        # The code of an error event inside a stream that began with HTTP 200
        # (Gemini, Chat Completions servers such as OpenRouter), as sent.
        self.code = code
        # Raised for such an event, with a code or without one: its text is
        # the server's message, never read for a status (`_status`).
        self.in_stream = in_stream


# A model blip: the server was busy or failed, or the connection did. Planning
# the same turn once more usually works (fix for "a single network error ends
# the task"). Anything else (a refused key, a bad request, a missing model) is
# not retried. 529 is Anthropic's "overloaded".
# A 429 counts for callers with one retry; the brain waits longer (limit_delay).
BLIP_STATUS = frozenset({429, 500, 502, 503, 504, 529})
BLIP_WAIT_S = 1.0
BLIP_MAX_WAIT_S = 5.0
# A limit of so many requests a minute (free models, new accounts): the turn
# waits until the service takes requests again. A day's limit is not waited for.
LIMIT_MAX_WAIT_S = 60.0
LIMIT_TOTAL_WAIT_S = 120.0  # in a row, for one turn
LIMIT_WAITS_S = (1.0, 5.0, 15.0, 30.0)  # at least, by try; services often do not say how long
# The adapters' own form for an HTTP error, "HTTP 503 from host: ...", at the
# start of the message. A status that a server's message quotes further on
# ("Earlier HTTP 529 from gateway") is not the status of this reply.
_HTTP_STATUS = re.compile(r"HTTP (\d{3}) from ")
# How servers refuse a request that does not fit in the model's context: Ollama
# (two forms), llama.cpp (two forms), vLLM (two forms), LM Studio (two forms).
_NO_ROOM = re.compile(
    r"longer than the context length|exceeds the available context size|larger than the max context size|"
    r"maximum context length|longer than the maximum model length|greater than the context length|"
    r"loaded with context length",
    re.I,
)


def parse_retry_after(value: str | None) -> float | None:
    """Retry-After in seconds (the delta form; an HTTP date is ignored)."""
    try:
        s = float((value or "").strip())
    except ValueError:
        return None
    return s if s >= 0 and math.isfinite(s) else None


def _chain(exc: BaseException):
    seen: set[int] = set()
    e: BaseException | None = exc
    while e is not None and id(e) not in seen:
        seen.add(id(e))
        yield e
        e = e.__cause__ or e.__context__


def _status(e: BaseException) -> int | None:
    if not isinstance(e, ProviderError):
        return None
    status = getattr(e, "status", None)
    if status is not None:
        return status
    if getattr(e, "in_stream", False):
        # An error event inside a stream: its own code decides, and with no
        # code it is not retried. Never an "HTTP 529" that its message quotes.
        return stream_status(getattr(e, "code", None))
    m = _HTTP_STATUS.match(str(e))
    return int(m.group(1)) if m else None


def _network(e: BaseException) -> bool:
    # Timeouts (connect, read, write, pool), a refused or failed connection,
    # and a stream the server dropped part way. Imported here: the safety
    # gate imports this module, and the parity fixture generators import the
    # gate with the standard library only.
    import httpx

    return isinstance(e, (httpx.TimeoutException, httpx.ConnectError, httpx.ReadError, httpx.RemoteProtocolError))


def _limit(e: BaseException) -> bool:
    """The service takes no more requests from this account for now. A 402 with
    a time is OpenRouter holding a small balance back while requests still run."""
    status = _status(e)
    return status == 429 or (status == 402 and getattr(e, "retry_after", None) is not None)


def limited(exc: BaseException) -> bool:
    return any(_limit(e) for e in _chain(exc))


def limit_delay(exc: BaseException, tries: int = 0, waited: float = 0.0) -> float | None:
    """Seconds until the service that limits this account takes the turn, or
    None: no limit, not over within LIMIT_MAX_WAIT_S, or waited for long enough
    (`tries` waits of `waited` seconds together)."""
    for e in _chain(exc):
        if not _limit(e):
            continue
        stated = getattr(e, "retry_after", None) or 0.0
        if tries >= len(LIMIT_WAITS_S) or stated > LIMIT_MAX_WAIT_S or refusal(e) != "limit":
            return None
        wait = max(LIMIT_WAITS_S[tries], stated + 1 if stated else 0.0)
        return wait if waited + wait <= LIMIT_TOTAL_WAIT_S else None
    return None


def _limit_step(wait: float) -> str:
    if wait <= LIMIT_MAX_WAIT_S:
        return "Wait a minute or pick another model."
    if not math.isfinite(wait):
        return "The limit of this model is used up. Pick another model, add credit or try again tomorrow."
    left = f"{math.ceil(wait / 60)} minutes" if wait < 5400 else f"{round(wait / 3600)} hours"
    return f"The limit of this model is used up for about {left}. Pick another model or try again then."


# The message the Anthropic adapter raises for an SSE error event.
_ANTHROPIC_OVERLOADED = "Anthropic error: overloaded_error"


def _overloaded(e: BaseException) -> bool:
    # Anthropic can also say it is overloaded inside a stream that began with
    # HTTP 200: an SSE error event of type overloaded_error, which the adapter
    # raises with no status. Only that exact error: not an HTTP error whose
    # body names it (its status decides), and not another provider's 4xx event
    # whose message quotes it (a relay can pass an Anthropic body through).
    return isinstance(e, ProviderError) and _status(e) is None and str(e) == _ANTHROPIC_OVERLOADED


# What OpenAI and Anthropic call a failure of their own, or a limit of requests
# a minute, in an error event inside a stream.
STREAM_CODES = {
    "server_error": 500,
    "server_is_overloaded": 503,
    "rate_limit_exceeded": 429,
    "slow_down": 429,
    "api_error": 500,
    "timeout_error": 504,
    "rate_limit_error": 429,
}


def stream_status(code: object) -> int | None:
    """The status for an error event inside a stream that began with HTTP 200:
    its numeric code (Gemini, Chat Completions servers such as OpenRouter) when
    that is in BLIP_STATUS, a busy server or a limit of requests, or its name
    in STREAM_CODES. Any other code, name or none gives None: not retried."""
    if isinstance(code, str):
        return STREAM_CODES.get(code)
    return code if type(code) is int and code in BLIP_STATUS else None


def blip_delay(exc: BaseException) -> float | None:
    """Seconds to wait before planning the turn once more, or None when the
    failure is not a blip. Retry-After is honoured up to BLIP_MAX_WAIT_S."""
    for e in _chain(exc):
        if _status(e) in BLIP_STATUS:
            wait = getattr(e, "retry_after", None)
            return min(BLIP_MAX_WAIT_S, wait) if wait is not None else BLIP_WAIT_S
        if _network(e) or _overloaded(e):
            return BLIP_WAIT_S
    return None


# What `_http._safe_error_text` says for an error body that is a web page.
WEB_PAGE = "a web page, not a model's reply"
_ANSWERED_BY = re.compile(r"HTTP \d{3} from (\S+?)(?::\s|$)|(\S+) sent no stream events")


def _blocked_on_the_way(e: BaseException, status: int | None) -> str | None:
    """The network answered in the model's place: a sign-in page, a company
    filter or a proxy. The key and the model are not the cause."""
    from urllib.request import getproxies

    import httpx

    from ..config import _is_loopback

    look = "Open any website in your browser: this network may want you to sign in"
    if isinstance(e, ProviderError):
        redirected = status is not None and 300 <= status < 400
        page = status in (401, 403, 451, 511) and WEB_PAGE in str(e)
        page = page or (status is None and "(reply type text/html)" in str(e))
        host = _ANSWERED_BY.match(str(e))
        here = host and _is_loopback(host[1] or host[2])  # a model server on this computer
        if (redirected or page) and not here:
            return f"A web page answered instead of the model. {look}, or it may block this service."
    if isinstance(e, httpx.ProxyError):
        if "407" in str(e):
            return (
                "Your network's proxy wants a name and password. Set HTTPS_PROXY to "
                "http://NAME:PASSWORD@HOST:PORT and start Freefall again, or use another network."
            )
        return "Check your connection or proxy, then try again."
    if isinstance(e, httpx.InvalidURL) and "Invalid port" in str(e) and getproxies():
        return (
            "The address of your proxy cannot be read. In its password in HTTPS_PROXY write # as %23, / as %2F "
            "and ? as %3F, then start Freefall again."
        )
    if isinstance(e, httpx.ConnectError) and "CERTIFICATE_VERIFY_FAILED" in str(e):
        try:
            if _is_loopback(e.request.url.host):
                return None
        except RuntimeError:  # raised without a request
            pass
        return f"The secure connection could not be checked. {look}. Also check this computer's date."
    return None


# How `_http._safe_error_text` starts when only a field of the reply, or the end of a long message, says which limit it is.
DAILY = "daily limit"  # Gemini
NOT_IN_PLAN = "not in this plan"  # Gemini
SPENT = "spending limit"  # OpenRouter: one set for the key, the member or the workspace
IN_FLIGHT = "requests still running"  # OpenRouter: over in a moment
_NO_CREDIT = re.compile(r"credit balance is too low|insufficient_quota", re.I)  # Anthropic (400), OpenAI (429)
_BAD_KEY = re.compile(r"API key (?:not valid|expired)", re.I)  # Gemini (400)
_NO_MODEL = re.compile(r"does not have access to model", re.I)  # OpenAI (403): the key works, for other models
_FOR_TODAY = re.compile(DAILY + r"|\bper-day\b", re.I)  # Gemini, OpenRouter's free models


REFUSED = {
    "credit": "Your account with this provider does not have enough credit. Add credit on its website or pick "
    "another model.",
    "budget": "The spending limit of this key is used up. Raise it on the provider's website or pick another model.",
    "key": "Re-enter the key in Settings > Models (or check the key variable for the command line).",
    "plan": "Your plan with this provider does not include this model. Pick another model or check the plan on its "
    "website.",
    "today": "Today's limit for this model is used up. Pick another model or try again tomorrow.",
    "limit": "Wait a minute or pick another model.",
}


def refusal(e: BaseException) -> str | None:
    """Why the provider refused this call (a key of REFUSED), None for any other failure."""
    status, text = _status(e), str(e)
    if status in (402, 403) and SPENT in text:
        return "budget"
    if status == 402 and (IN_FLIGHT in text or getattr(e, "retry_after", None) is not None):
        return "limit"  # OpenRouter: over in a moment
    if status == 402 or (status in (400, 429) and _NO_CREDIT.search(text)):
        return "credit"
    if status == 403 and _NO_MODEL.search(text):
        return "plan"
    if status in (401, 403) or (status == 400 and _BAD_KEY.search(text)):
        return "key"
    if status != 429:
        return None
    if NOT_IN_PLAN in text:
        return "plan"
    return "today" if _FOR_TODAY.search(text) else "limit"


def too_long(exc: BaseException) -> bool:
    """The model server refused the request because it does not fit in the
    model's context. Ollama gives a model 4,096 tokens on a PC with less than
    24 GB of graphics memory, and one app's picture and controls can need
    more. Any other bad request is not this. LM Studio says it in an error
    event of a stream that began with HTTP 200, so there is no status."""
    return any(
        isinstance(e, ProviderError) and _status(e) in (400, None) and _NO_ROOM.search(str(e)) for e in _chain(exc)
    )


# How servers refuse a picture for a model that reads text only: OpenRouter,
# OpenAI, DeepSeek, Ollama, llama.cpp, vLLM, LM Studio.
_NO_PICTURES = re.compile(
    r"(?:support|missing data required for) image input|image input is not supported|"
    r"image_url\W{1,3}is (?:not|only) supported|unknown variant \W?image_url|"
    r"at most 0 image|not a multimodal model|not support images(?=[.,;\"]|$)|image inputs are not supported",
    re.I,
)


def reads_text_only(error: str) -> bool:
    """The server refused the picture of the screen: this model cannot see it."""
    return bool(_NO_PICTURES.search(error))


def next_step(exc: BaseException) -> str | None:
    """What the user can do about a failed model call, in one sentence."""
    if too_long(exc):
        return (
            "This window is too much for the model's context length. For a model on this computer, set it to 16k "
            "or more (in Ollama: Settings), then try again. Or pick another model."
        )
    for e in _chain(exc):
        status = _status(e)
        if step := _blocked_on_the_way(e, status):
            return step
        if isinstance(e, ProviderError) and reads_text_only(str(e)):
            return "This model cannot see your screen: it reads text only. Pick a model that takes images."
        if why := refusal(e):
            from ..config import from_tray

            if why == "key" and from_tray():
                return "Enter the key again in Settings (Freefall tray icon) and press Save."
            if why == "limit":
                return _limit_step(getattr(e, "retry_after", None) or 0.0)
            return REFUSED[why]
        if status in BLIP_STATUS or _overloaded(e):
            return "Try again in a minute or pick another model."
        if _network(e):
            return "Check your connection or proxy, then try again."
    return None


def unreadable_reply(exc: BaseException) -> bool:
    """The model server ended the stream because it could not parse the
    model's own reply (public #1060): Ollama runs its Qwen tool-call parser
    over every reply, even with no tools sent, and a line that looks like
    `<tool_call>` XML ends the stream with an error event such as "XML syntax
    error on line 3: unexpected EOF" ("qwen tool call parsing failed" in its
    log). The request itself was fine, so planning the turn once more can
    work. Any other provider error is not this."""
    if not isinstance(exc, ProviderError):
        return False
    text = str(exc).lower()
    return "xml syntax error" in text or "tool call parsing failed" in text


# Stop reasons of a reply the model finished: Chat Completions finish_reason
# and Gemini finishReason. The token limit ("length", "MAX_TOKENS") is reported
# as `truncated` instead; any other reason means the reply was cut short.
FINISHED_REASONS = frozenset({"stop", "tool_calls", "function_call", "STOP"})
# Stop reasons of a reply that failed for a technical reason: writing the same
# line again is fine, as after a dropped stream. Every other reason counts as
# the service stopping the reply because of its content (content_filter,
# SAFETY, RECITATION, one not known here): the model is not asked for it again.
FAILED_REASONS = frozenset({"insufficient_system_resource", "error"})


@dataclass
class StreamTiming:
    """Wall-clock marks (time.monotonic seconds) for one streamed request."""

    request_start: float = field(default_factory=time.monotonic)
    headers_at: float | None = None  # response headers received (transport done)
    first_token_at: float | None = None  # first non-empty text delta
    done_at: float | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    # The reply stopped at the output token limit (max_tokens): its last
    # line may be cut in the middle, so the loop does not run it.
    truncated: bool = False
    # Whether the reply ended normally: its stop event arrived with a normal
    # reason (see FINISHED_REASONS), or `[DONE]` arrived and no reason did. None: this adapter does not track it, or
    # raises on a missing one itself. False: the stream closed without one, or
    # the reply was stopped for another reason (a content filter, an aborted
    # request), so the loop does not run an unfinished last line that acts.
    finished: bool | None = None
    # The stop reason, as sent. None: the stream closed without one.
    stop_reason: str | None = None

    def mark_stop(self, reason: object) -> None:
        if isinstance(reason, str) and reason:
            self.stop_reason = reason
            if reason in FINISHED_REASONS:
                self.finished = True

    def mark_end(self) -> None:
        """The stream sent its own end marker, `[DONE]`. A server that sends no
        stop reason ends a finished reply this way; a reason it did send wins."""
        if self.finished is False and self.stop_reason is None:
            self.finished = True

    @property
    def may_resend(self) -> bool:
        """May the model be asked to write its unfinished last line again?"""
        return self.stop_reason is None or self.stop_reason in FAILED_REASONS

    def mark_headers(self) -> None:
        if self.headers_at is None:
            self.headers_at = time.monotonic()

    def mark_token(self) -> None:
        if self.first_token_at is None:
            self.first_token_at = time.monotonic()

    def mark_done(self) -> None:
        self.done_at = time.monotonic()


@runtime_checkable
class Provider(Protocol):
    name: str  # "openai:gpt-6.1-terra"
    supports_images: bool
    supports_audio_in: bool

    def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        """Yield text deltas. Implemented as `async def ... yield`."""
        ...
