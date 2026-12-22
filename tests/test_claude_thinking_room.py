"""With an Anthropic key, a model that thinks for a moment still gets to write.

Claude 5 thinks unless it is told not to, and Anthropic counts that into
max_tokens. A planner turn may have 600 tokens, so a longer thought used them up
before a line was written and the task ended with "the planner returned no
text". Offline: a made-up service that follows this rule.
"""

import asyncio
import json

import httpx
import pytest

from freefall.decide.fake import FakeDecider
from freefall.providers import _http, get_provider
from freefall.providers.anthropic import THINKING_HEADROOM, build_payload
from freefall.providers.base import Message
from test_brain import _clicks, _live
from test_providers import cfg_with, sse


def click_the_button(monkeypatch, thinks):
    """The model thinks `thinks` tokens on each turn, then writes a line of 20."""
    limits = []

    def service(request):
        limits.append(json.loads(request.content)["max_tokens"])
        start = [
            {"type": "message_start", "message": {"usage": {"input_tokens": 1100}}},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}},
            {"type": "content_block_stop", "index": 0},
        ]
        if fits := thinks + 20 <= limits[-1]:
            line = "click 640 300\n" if len(limits) == 1 else 'done "ok"\n'
            start.append({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": line}})
        end = {"stop_reason": "end_turn" if fits else "max_tokens"}
        used = {"output_tokens": min(thinks + 20, limits[-1])}
        return sse([*start, {"type": "message_delta", "delta": end, "usage": used}, {"type": "message_stop"}])

    client = httpx.AsyncClient(transport=httpx.MockTransport(service))
    monkeypatch.setattr(_http, "client", lambda *a, **kw: client)
    brain, _, backend, _ = _live("", FakeDecider({"risk": 0, "step_done": 0.9}), max_turns=4)
    brain.provider = get_provider("anthropic:claude-haiku-5-5", cfg_with(monkeypatch, ANTHROPIC_API_KEY="k"))
    return asyncio.run(brain.run("click the button")), _clicks(backend), limits


@pytest.mark.parametrize("thinks", [50, 700, 5000])
def test_a_thought_leaves_room_for_the_line(monkeypatch, thinks):
    result, clicks, limits = click_the_button(monkeypatch, thinks)
    assert (result.status, clicks) == ("done", 1), result.error
    assert limits == [600 + THINKING_HEADROOM] * 2


@pytest.mark.parametrize(
    ("model", "room"),
    [
        ("claude-haiku-5-5", True),
        ("claude-sonnet-5", True),
        ("claude-opus-5-5-20260401", True),
        ("claude-fable-5-2", True),
        ("claude-haiku-4-5", False),
        ("claude-opus-4-8", False),
        ("claude-opus-4-20250514", False),
        ("claude-3-5-haiku-20241022", False),
    ],
)
def test_only_models_that_think_unasked_get_it(model, room):
    payload = build_payload(model, [Message("user", "go")], [], 600)
    assert payload["max_tokens"] == 600 + (THINKING_HEADROOM if room else 0)
