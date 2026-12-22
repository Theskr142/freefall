"""Small shared HTTP helpers for adapters (httpx only, no vendor SDKs)."""

from __future__ import annotations

import asyncio
import json
import math
import re
import time
from typing import Any, AsyncIterator

import httpx

from ..config import _is_loopback, from_tray
from ..redact import redact_provider_text
from .base import (
    DAILY,
    IN_FLIGHT,
    NOT_IN_PLAN,
    SPENT,
    WEB_PAGE,
    ProviderError,
    StreamTiming,
    parse_retry_after,
    reads_text_only,
    stream_status,
)

DEFAULT_TIMEOUT = httpx.Timeout(connect=10.0, read=60.0, write=30.0, pool=10.0)
# A model server on this computer (Ollama, LM Studio, vLLM...) may need well
# over a minute before its first token on a modest GPU or the CPU, most of it
# reading a large screenshot (public #1225). Nothing is billed and nothing
# leaves the machine, so it gets longer; the task's own time limit
# (max_seconds) still ends a run that takes too long.
LOCAL_TIMEOUT = httpx.Timeout(connect=10.0, read=300.0, write=30.0, pool=10.0)


def timeout_for(url: str) -> httpx.Timeout:
    """LOCAL_TIMEOUT for a loopback server, DEFAULT_TIMEOUT for anything else."""
    try:
        host = httpx.URL(url).host
    except Exception:
        return DEFAULT_TIMEOUT
    return LOCAL_TIMEOUT if host and _is_loopback(host) else DEFAULT_TIMEOUT


USER_AGENT = "freefall/0.1"
# A reply is complete at its last event ([DONE], message_stop), but the
# server still has to end the response, and a connection is only kept for
# the next request when its response was read to that end. The end follows
# the last event at once. A server that holds it back is waited for this
# long, once, then left alone for REPLY_END_RETRY_S.
REPLY_END_S = 0.25
REPLY_END_RETRY_S = 60.0
_no_reply_end: dict[str, float] = {}  # origin -> monotonic time until which its replies are not read to the end

# base URL -> (event loop, pooled client). An httpx.AsyncClient belongs to
# the loop that first used it (its pool holds loop-owned sockets and locks),
# so a client from a finished loop must never be handed to the next one: the
# CLI runs several asyncio.run() blocks in one process.
_clients: dict[str, tuple[asyncio.AbstractEventLoop, httpx.AsyncClient]] = {}


def _origin(url: str) -> str:
    """Keep local and remote pools separate without caching paths or query strings."""
    target = httpx.URL(url)
    return f"{target.scheme}://{target.netloc.decode('ascii')}"


def client(base_url: str = "") -> httpx.AsyncClient:
    """One pooled client per base URL and event loop so TLS sessions are reused."""
    loop = asyncio.get_running_loop()
    entry = _clients.get(base_url)
    if entry is None or entry[0] is not loop or entry[1].is_closed:
        # Match doctor: a local model should not require NO_PROXY to be reachable.
        c = httpx.AsyncClient(
            timeout=timeout_for(base_url),
            headers={"user-agent": USER_AGENT},
            trust_env=not _is_loopback(httpx.URL(base_url).host),
        )
        _clients[base_url] = (loop, c)
    else:
        c = entry[1]
    return c


async def aclose_all() -> None:
    """Close this loop's pooled clients. Clients from another loop cannot be
    closed safely from here; they are dropped and reclaimed by the GC."""
    loop = asyncio.get_running_loop()
    for key in [k for k, (owner, _) in _clients.items() if owner is loop]:
        await _clients.pop(key)[1].aclose()


def _kind_of_limit(err: dict, text: str) -> str | None:
    """Which limit refused the call, when the message does not say it plainly or
    says it too late: next_step reads this from the front of the cut text."""
    if ", limit: 0," in text:  # Gemini
        return NOT_IN_PLAN
    if "PerDay" in json.dumps(err.get("details")):  # Gemini: only the id of the quota says so
        return DAILY
    metadata = err.get("metadata")  # OpenRouter
    source = metadata.get("limit_source") if isinstance(metadata, dict) else None
    if source == "openrouter_in_flight_budget":
        return IN_FLIGHT
    if source in ("openrouter_key_limit", "openrouter_guardrail_budget", "openrouter_workspace_budget"):
        return SPENT
    return None


def _safe_error_text(body: bytes, limit: int = 400) -> str:
    """Error message only, with credentials scrubbed. Drops account ids and
    other echoed fields; keeps the error code when the body has one."""
    text, tail = body.decode("utf-8", "replace"), ""
    if text.lstrip("\ufeff \t\r\n").lower().startswith(("<!doctype html", "<html")):
        return WEB_PAGE
    try:
        data = json.loads(text)
        err = data.get("error", data) if isinstance(data, dict) else data
        if isinstance(err, list) and err and isinstance(err[0], dict):
            err = err[0].get("error", err[0])
        if isinstance(err, dict):
            text = str(err.get("message") or err.get("type") or err.get("status") or err)
            code = err.get("code") or err.get("status")
            if isinstance(code, (str, int)) and str(code) not in text:
                # After the message, not before: "invalid_api_key: Incorrect..."
                # reads to redact() as "api_key: <value>" and loses a word.
                tail = f" ({redact_provider_text(str(code))[:60]})"
            if kind := _kind_of_limit(err, text):
                text = f"{kind}: {text}"
        else:
            text = str(err)
    except (ValueError, AttributeError):
        pass
    # Scrub before cutting, so a key is never left half-visible at the limit.
    text = redact_provider_text(text + tail)
    if len(text) > limit and text.endswith(tail):  # the code says what a long message is about
        return text[: limit - len(tail)] + tail
    return text[:limit]


# An OpenAI account without credit; Anthropic's spend limit of the month;
# Gemini's day limit and a model outside the plan, both with a retryDelay of
# seconds.
_USED_UP = re.compile(rb"insufficient_quota|enforced_spend_limit_reached|PerDay|, limit: 0,")
_AGAIN_IN = re.compile(rb"try again in (?:(\d+)h)?(?:(\d+)m(?!s))?(?:(\d+(?:\.\d+)?)(m?)s)?")  # "7m12s", "20ms"


def stated_wait(resp: httpx.Response, body: bytes) -> float | None:
    """Seconds the service asks to wait, inf when waiting does not help today,
    None when it does not say: Retry-After, OpenRouter's X-RateLimit-Reset
    (milliseconds since 1970), or the text of Gemini and OpenAI."""
    wait = parse_retry_after(resp.headers.get("retry-after"))
    if resp.status_code != 429:
        return wait
    if _USED_UP.search(body):
        return math.inf
    if wait is not None:
        return wait
    reset = parse_retry_after(resp.headers.get("x-ratelimit-reset"))
    if reset is not None and reset > 1e12:
        return max(0.0, reset / 1000 - time.time())
    return _wait_in_text(body)


def stream_wait(error: object) -> float | None:
    """The same for the error of an event inside a stream: only its text can
    say so. Give this the error, never the whole event: that can carry the
    model's own words."""
    if not isinstance(error, dict) or stream_status(error.get("code") or error.get("type")) != 429:
        return None
    return _wait_in_text(json.dumps(error).encode())


def _wait_in_text(body: bytes) -> float | None:
    if _USED_UP.search(body):
        return math.inf
    delay = re.search(rb'"retryDelay"\s*:\s*"([\d.]+)s"', body)
    if delay:
        return parse_retry_after(delay[1].decode())
    if (said := _AGAIN_IN.search(body)) and any(said.groups()):
        hours, minutes, seconds = (float(n or 0) for n in said.groups()[:3])
        return hours * 3600 + minutes * 60 + seconds / (1000 if said[4] else 1)
    return math.inf if b"per-day" in body else None


async def read_to_end(rest: AsyncIterator[Any], url: str | httpx.URL) -> None:
    """Call after the last event of a reply, with what is left to iterate.

    Stopping there left the response unread, so the connection was closed
    and every planner turn opened a new one: a TCP and a TLS handshake
    before each request. Reading the rest (the end of the response, nothing
    more) keeps the connection for the next turn. HTTPS only: without a TLS
    handshake a new connection costs next to nothing, so a local server is
    read exactly as before. The reply is already complete, so nothing here
    fails or holds it: see REPLY_END_S."""
    target = httpx.URL(url)
    if target.scheme != "https":
        return
    origin = _origin(str(target))
    if _no_reply_end.get(origin, 0.0) > time.monotonic():
        return
    try:
        async with asyncio.timeout(REPLY_END_S):
            async for _ in rest:
                pass
    except TimeoutError:
        _no_reply_end[origin] = time.monotonic() + REPLY_END_RETRY_S
    except Exception:
        pass  # a connection that broke after the last event is simply not reused


async def _sse_data(resp: httpx.Response, timing: StreamTiming | None = None) -> AsyncIterator[str | None]:
    """Mark event boundaries with None, including a missing final blank line."""
    saw_data = done = False
    lines = resp.aiter_lines()
    async for line in lines:
        if not line:
            yield None
        elif line.startswith("data:"):
            data = line[5:].strip()
            if not data:
                continue
            saw_data = True
            if data == "[DONE]":
                done = True
                await read_to_end(lines, resp.url)
                break
            yield data
    if not saw_data:
        kind = resp.headers.get("content-type", "").split(";")[0] or "no content type"
        raise ProviderError(f"{resp.url.host} sent no stream events (reply type {kind})")
    yield None
    # After the last event: it may still bring the stop reason.
    if done and timing:
        timing.mark_end()


def model_not_found_hint(model_spec: str) -> str:
    """After a 404: which model Freefall asked for, and where that name is
    set (public #1276: a config model that was not the one used)."""
    vendor = model_spec.partition(":")[0]
    if from_tray():
        return (
            f' Freefall asked this server for the model "{model_spec}". Enter one the server has in '
            f"Settings (Freefall tray icon), as {vendor}:<model name>, and press Save."
        )
    return (
        f' Freefall asked this server for the model "{model_spec}", from the `provider` setting.'
        " Pick a model the server has: in the app, Settings > Models; in ~/.config/freefall/config.toml,"
        f' provider = "{vendor}:<model name>".'
    )


async def sse_json(
    url: str,
    *,
    headers: dict[str, str],
    payload: dict[str, Any],
    timing: StreamTiming | None = None,
    base_url: str = "",
    model_spec: str = "",
) -> AsyncIterator[dict[str, Any]]:
    """POST `payload` and yield each SSE `data:` JSON object as it arrives.
    `model_spec` ("ollama:qwen2.5vl:7b") is named when the server answers 404."""
    c = client(base_url or _origin(url))
    async with c.stream("POST", url, headers=headers, json=payload) as resp:
        if timing:
            timing.mark_headers()
        if resp.status_code >= 400:
            body = await resp.aread()
            text = f"HTTP {resp.status_code} from {httpx.URL(url).host}: {_safe_error_text(body)}"
            if resp.status_code == 404 and model_spec and not reads_text_only(text):
                text += model_not_found_hint(model_spec)
            raise ProviderError(
                text,
                status=resp.status_code,
                retry_after=stated_wait(resp, body),
            )
        pending: list[str] = []
        async for data in _sse_data(resp, timing):
            if data is None:
                if not pending:
                    continue
                raw = "\n".join(pending)
                pending.clear()
            elif pending:
                pending.append(data)
                continue
            else:
                # Some compatible servers omit separators between complete objects.
                raw = data
            try:
                event = json.loads(raw)
            except json.JSONDecodeError as exc:
                # Only an incomplete first line can continue after a newline.
                if data is not None and exc.pos == len(raw):
                    pending.append(data)
                continue
            if isinstance(event, dict):
                yield event


async def post_json(
    url: str, *, headers: dict[str, str], payload: dict[str, Any], base_url: str = "", timeout: float | None = None
) -> dict[str, Any]:
    c = client(base_url or _origin(url))
    resp = await c.post(url, headers=headers, json=payload, timeout=timeout or timeout_for(url))
    if resp.status_code >= 400:
        raise ProviderError(
            f"HTTP {resp.status_code} from {httpx.URL(url).host}: {_safe_error_text(resp.content)}",
            status=resp.status_code,
            retry_after=stated_wait(resp, resp.content),
        )
    return resp.json()
