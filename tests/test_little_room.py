"""A model on this computer often has room for 4,096 tokens (Ollama's default below 24 GB graphics memory), and
one app's picture and controls can need more. A made-up Ollama refuses such a request in its own words; the app is a
made-up client. No model, no network, no real screen."""

import asyncio
import base64
import json
import re
from contextlib import asynccontextmanager
from io import BytesIO

import httpx
import pytest
from PIL import Image
from brain_host import as_brain_host
from test_brain import _clicks, _live
from test_server import send, until
from test_unreadable_reply_retry import Planner, turn_of
from ws_test_server import socket_dir, ws_connection

from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.providers import _http
from freefall.providers.base import ProviderError, too_long
from freefall.server import Hub
from freefall.server.session import HEADER


@pytest.fixture(autouse=True)
def _windows_brain(monkeypatch):
    as_brain_host(monkeypatch, "windows")


MAXIMISED = (1920, 1032)  # a maximised window on a 1920 x 1080 screen, above the taskbar
NAMES = ("Back", "Reload", "Search", "Settings", "Sign in", "Cart", "Add to cart", "Wish list", "My orders", "Delivery")


def tokens(body):
    """A close count: digits and signs are one token each, short words too; a picture is one per 32 x 32 pixels, at least
    1,024 (Qwen3-VL in Ollama)."""
    n = 15 + len(body["messages"][0]["content"]) // 4
    for part in body["messages"][-1]["content"]:
        if part["type"] == "text":
            n += len(re.findall(r"\d|[^\s\w]|[^\W\d_]+|\n", part["text"]))
        else:
            with Image.open(BytesIO(base64.b64decode(part["image_url"]["url"].split(",", 1)[1]))) as im:
                n += max(1024, round(im.width / 32) * round(im.height / 32))
    return n


# What Ollama 0.40.25 answered on a GitHub runner for 100 controls and a 1280 x 720 picture.
OLLAMA = (
    "the prompt is longer than the context length currently available to the model; shorten the prompt, adjust the "
    "context length in settings, or use a model with a longer context length"
)


class Ollama:
    def __init__(self, monkeypatch, room=4096, replies=('done "ok"\n',), refusal=None):
        self.room, self.replies, self.refusal = room, list(replies), refusal
        self.asked = []  # (tokens, listed controls, picture size, took it)
        self.texts = []
        c = httpx.AsyncClient(transport=httpx.MockTransport(self.answer))
        monkeypatch.setattr(_http, "client", lambda base_url="": c)

    def answer(self, request):
        body = json.loads(request.content)
        n = tokens(body)
        parts = body["messages"][-1]["content"]
        text = next(p["text"] for p in parts if p["type"] == "text")
        with Image.open(BytesIO(base64.b64decode(parts[0]["image_url"]["url"].split(",", 1)[1]))) as im:
            size = im.size
        self.texts.append(text)
        took = n < self.room and not self.refusal
        self.asked.append((n, len(re.findall(r"^#\d+ (?:button|link|row) ", text, re.M)), size, took))
        if not took:
            words = self.refusal or OLLAMA
            return httpx.Response(400, json={"error": {"message": words, "type": "invalid_request_error"}})
        event = {"choices": [{"index": 0, "delta": {"content": self.replies.pop(0)}, "finish_reason": "stop"}]}
        return httpx.Response(200, text=f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n")


def controls(count, size):
    w, h = size
    return [
        dict(n=i + 1, role=("button", "link", "row")[i % 3], title=NAMES[i % len(NAMES)],
             x=20 + (i % 6) * (w // 7), y=20 + (i // 6) * (h // 27), w=120, h=24)
        for i in range(count)
    ]  # fmt: skip


async def picture(ws, seq, size, color="white"):
    buf = BytesIO()
    Image.new("RGB", size, color).save(buf, "JPEG")
    await ws.send(HEADER.pack(1, 0.5, seq) + buf.getvalue())
    await send(ws, "media.frame.meta", seq=seq, display=7)


@asynccontextmanager
async def windows_app(model, count, size=MAXIMISED):
    cfg = Config(provider=f"ollama:{model}", decider="local", stt="fake:search")
    cfg.verify_done = False
    hub = Hub(cfg)
    with socket_dir() as tmp:
        async with ws_connection(hub.websocket, tmp + "/ws") as ws:
            await send(ws, "session.create", mode="background", modes=["dry-run", "background"], platform="windows",
                       target_app="Made-up shop")  # fmt: skip
            await until(ws, "session.created")
            await picture(ws, 17, size)
            s = next(iter(hub.sessions))
            await s.ring.wait_first()
            await send(ws, "ax.elements", table="t1", frame_seq=17, frame=list(size), elements=controls(count, size))
            await asyncio.sleep(0.05)
            yield ws, s


async def ask(ws, clicks=0, size=MAXIMISED):
    """One typed request. The client says yes to `clicks` commands; returns them and what the person read."""
    await send(ws, "input.text.append", text="put the blue mug in the basket please")
    ran, seq = [], 17
    async with asyncio.timeout(15):
        while True:
            event = json.loads(await ws.recv())
            kind, d = event["type"], event["data"]
            if kind == "error":
                return ran, d["message"]
            if kind == "task.updated" and d.get("state") == "done":
                return ran, None
            if kind == "computer.commands":
                for c in d["cmds"]:
                    ran.append(c)
                    await send(ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)])
                seq += 1
                await picture(ws, seq, size, "lightblue" if seq % 2 else "white")
                await send(ws, "ax.elements", table="t1", frame_seq=seq, frame=list(size), unchanged=True)


def test_a_window_with_many_controls_works_with_a_model_that_has_little_room(monkeypatch):
    monkeypatch.setattr("freefall.server.session.get_decider", lambda *_: FakeDecider({"risk": 0, "step_done": 0.7}))
    ollama = Ollama(monkeypatch, replies=["press #7\n", 'done "the mug is in the basket"\n'])

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 150) as (ws, _):
            return await ask(ws)

    ran, read = asyncio.run(run())
    assert read is None, read
    assert [c["line"] for c in ran][:1] == ["press #7"]
    # The model is told that the list was cut, so a missing button is not taken for "not there".
    assert ", more not listed)" not in ollama.texts[0] and ", more not listed)" in ollama.texts[1]
    # Refused once, then the first controls and a smaller picture, and so on to the end of the task.
    assert [took for *_, took in ollama.asked] == [False] + [True] * (len(ollama.asked) - 1)
    assert all(count == 50 and max(size) == 1280 for _, count, size, took in ollama.asked if took)


def test_a_click_still_lands_where_the_model_points(monkeypatch):
    Ollama(monkeypatch, replies=["click 500 500\n", 'done "ok"\n'])

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 150) as (ws, _):
            return await ask(ws)

    ran, read = asyncio.run(run())
    target = ran[0]["target"]
    assert abs(target["x"] - 960) <= 2 and abs(target["y"] - 516) <= 2  # the middle of the window as the app sent it


@pytest.mark.parametrize("model", ["qwen3-vl:4b-instruct", "qwen2.5vl:3b"])
def test_when_even_less_does_not_fit_the_person_reads_what_to_change(monkeypatch, model):
    ollama = Ollama(monkeypatch, room=2048)

    async def run():
        async with windows_app(model, 150) as (ws, _):
            return await ask(ws)

    _, read = asyncio.run(run())
    assert len(ollama.asked) == 2  # not again and again
    assert "Ollama" in read and "context length" in read and "16k" in read


def test_a_request_that_fits_goes_out_once_and_in_full(monkeypatch):
    ollama = Ollama(monkeypatch, room=16384)

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 150) as (ws, _):
            return await ask(ws)

    _, read = asyncio.run(run())
    assert ollama.asked[0][1:] == (150, MAXIMISED, True)
    assert all(took for *_, took in ollama.asked)


def test_another_refused_request_is_not_sent_again(monkeypatch):
    ollama = Ollama(monkeypatch, refusal="invalid image input")

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 150) as (ws, _):
            return await ask(ws)

    _, read = asyncio.run(run())
    assert len(ollama.asked) == 1 and "invalid image input" in read and "16k" not in read


NO_ROOM = ProviderError(f"HTTP 400 from 127.0.0.1: {OLLAMA}", status=400)


def brain_with(*replies, **cfg):
    brain, _, backend, _ = _live("", decider=FakeDecider({"risk": 0, "step_done": 0.99}), **cfg)
    brain.provider = Planner(*replies)
    return brain, backend


def test_the_second_request_is_the_same_turn_and_keeps_its_feedback():
    brain, backend = brain_with(NO_ROOM, "click 100 200\n", max_turns=1)
    brain.feedback.append("the last click changed nothing")
    result = asyncio.run(brain.run("open the report"))
    calls = brain.provider.calls
    assert result.status != "error" and _clicks(backend) == 1
    assert [turn_of(c) for c in calls] == ["Turn 1 of 1"] * 2
    assert all("the last click changed nothing" in c["messages"][-1].content for c in calls)


def test_a_stop_between_the_two_requests_holds():
    brain, backend = brain_with(NO_ROOM, "click 100 200\n", max_turns=2)
    brain.print = lambda text: "once more" in text and brain.killswitch.trigger("user")
    result = asyncio.run(brain.run("open the report"))
    assert result.status == "stopped" and len(brain.provider.calls) == 1 and _clicks(backend) == 0


def test_the_next_task_starts_with_the_whole_window():
    brain, _ = brain_with('done "ok"\n')
    brain._tight = True
    asyncio.run(brain.run("open the report"))
    assert brain._tight is False


@pytest.mark.parametrize(
    "words, status, expected",
    [
        (OLLAMA, 400, True),
        ("input length (6012 tokens) exceeds the model's maximum context length (4096 tokens)", 400, True),
        ("request (6012 tokens) exceeds the available context size (4096 tokens), try increasing it", 400, True),
        ("input (6012 tokens) is larger than the max context size (4096 tokens). skipping", 400, True),
        ("This model's maximum context length is 4096 tokens. However, your prompt contains 6012 tokens", 400, True),
        ("The decoder prompt (length 6012) is longer than the maximum model length of 4096.", 400, True),
        ("The number of tokens to keep from the initial prompt is greater than the context length.", 400, True),
        ("However, the model is loaded with context length of only 4096 tokens, which is not enough.", 400, True),
        ("context length must be a positive number", 400, False),
        ("image exceeds the maximum size", 400, False),
        ("max_tokens is too large: 99999", 400, False),
        (OLLAMA, 500, False),
    ],
)
def test_only_a_request_that_does_not_fit_counts(words, status, expected):
    assert too_long(ProviderError(f"HTTP {status} from 127.0.0.1: {words}", status=status)) is expected
