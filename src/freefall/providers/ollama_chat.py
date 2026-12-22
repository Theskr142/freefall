"""Ollama's own chat request (`/api/chat`), for the Ollama on this computer.

Its OpenAI-compatible request splits a turn into a message with the picture and
a message with the text. When the two do not fit in the model's context, Ollama
drops the older message, the picture, and says nothing, so the model answers
without seeing the screen. Here the turn is one message, which Ollama keeps
whole or refuses in plain words (base.too_long).
"""

from __future__ import annotations

import base64
import json
from typing import Any, AsyncIterator, Sequence
from urllib.parse import urlsplit

import httpx

from ..config import _is_loopback
from . import _http
from .base import Frame, Message, ProviderError, StreamTiming


def chat_url(base_url: str, port: int) -> str:
    """`/api/chat` beside `/v1` of the Ollama at `port` on this computer, else
    "". A gateway on another port may speak only the OpenAI form."""
    try:
        parts = urlsplit(base_url)
        here = parts.port == port and _is_loopback(parts.hostname)
    except ValueError:
        return ""
    root = base_url.rstrip("/")
    return f"{root.removesuffix('/v1')}/api/chat" if here and root.endswith("/v1") else ""


def build_payload(model: str, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
    out: list[dict[str, Any]] = [{"role": m.role, "content": m.content} for m in messages]
    if images:
        if not out or out[-1]["role"] != "user":
            out.append({"role": "user", "content": ""})
        out[-1]["images"] = [base64.b64encode(f.jpeg).decode("ascii") for f in images]
    return {
        "model": model,
        "messages": out,
        "stream": True,
        "think": False,
        "truncate": False,  # refuse rather than leave something out
        "options": {"num_predict": max_tokens, "temperature": 0.2},
    }


async def events(
    url: str, *, headers: dict[str, str], payload: dict[str, Any], timing: StreamTiming, base_url: str
) -> AsyncIterator[dict[str, Any]]:
    """POST `payload` and yield each line of the answer as the event the
    OpenAI-compatible stream would have sent."""
    async with _http.client(base_url).stream("POST", url, headers=headers, json=payload) as resp:
        timing.mark_headers()
        if resp.status_code >= 400:
            body = await resp.aread()
            raise ProviderError(
                f"HTTP {resp.status_code} from {httpx.URL(url).host}: {_http._safe_error_text(body)}",
                status=resp.status_code,
            )
        seen = False
        async for line in resp.aiter_lines():
            try:
                ev = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(ev, dict):
                continue
            seen = True
            if "error" in ev:
                yield {"error": ev["error"]}
                return
            done = ev.get("done") is True
            text = (ev.get("message") or {}).get("content") or ""
            reason = (ev.get("done_reason") or "stop") if done else None
            yield {"choices": [{"delta": {"content": text}, "finish_reason": reason}]}
            if done:
                yield {
                    "choices": [],
                    "usage": {"prompt_tokens": ev.get("prompt_eval_count"), "completion_tokens": ev.get("eval_count")},
                }
                return
        if not seen:
            raise ProviderError(f"{httpx.URL(url).host} sent no answer")
