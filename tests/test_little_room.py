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
LONG = "Add this item to your list of saved offers, number {}"


def tokens(body):
    """A close count: digits and signs are one token each, short words too."""
    last = body["messages"][-1]["content"]
    parts = [last] if isinstance(last, str) else [p.get("text", "") for p in last]
    return 15 + sum(
        len(re.findall(r"\d|[^\s\w]|[^\W\d_]+|\n", text)) for text in (body["messages"][0]["content"], *parts)
    )


# What Ollama 0.40.25 answered on a GitHub runner when the text alone was too long.
OLLAMA = (
    "the prompt is longer than the context length currently available to the model; shorten the prompt, adjust the "
    "context length in settings, or use a model with a longer context length"
)
# And in llama.cpp's words, when it is the picture that does not fit.
LLAMA = "request ({} tokens) exceeds the available context size ({} tokens), try increasing it"
# LM Studio, which answers HTTP 200 and says it in the stream.
LM_STUDIO = (
    "Trying to keep the first 5514 tokens when context overflows. However, the model is loaded with context length of "
    "only 4096 tokens, which is not enough. Try to load the model with a larger context length"
)


class Ollama:
    """Counts as Ollama 0.40.25 does with Qwen3-VL (openai.go, prompt.go, routes.go): the text must fit, then the text and
    the real picture. Asked in the OpenAI form, the text and 768 for the picture must fit in between, or the picture is
    left out without a word."""

    def __init__(self, monkeypatch, room=4096, replies=('done "ok"\n',), refusal=None):
        self.room, self.replies, self.refusal = room, list(replies), refusal
        self.asked = []  # (outcome, listed controls, picture size)
        self.texts = []
        c = httpx.AsyncClient(transport=httpx.MockTransport(self.answer))
        monkeypatch.setattr(_http, "client", lambda base_url="": c)

    def answer(self, request):
        body = json.loads(request.content)
        own = request.url.path == "/api/chat"
        if own:
            text, (image,) = body["messages"][-1]["content"], body["messages"][-1]["images"]
        else:
            parts = body["messages"][-1]["content"]
            text = next(p["text"] for p in parts if p["type"] == "text")
            image = parts[0]["image_url"]["url"].split(",", 1)[1]
        with Image.open(BytesIO(base64.b64decode(image))) as im:
            size = im.size
        self.texts.append(text)
        n = tokens(body)
        seen = n + max(1024, round(size[0] / 32) * round(size[1] / 32))
        words, outcome = None, "taken"
        if self.refusal or n > self.room:
            words, outcome = self.refusal or OLLAMA, "refused"
        elif not own and n + 768 > self.room:
            outcome = "picture left out"
        elif seen > self.room:
            words, outcome = LLAMA.format(seen, self.room), "picture refused"
        self.asked.append((outcome, len(re.findall(r"^#\d+ (?:button|link|row) ", text, re.M)), size))
        if words:
            error = words if own else {"message": words, "type": "invalid_request_error"}
            return httpx.Response(400, json={"error": error})
        if own:
            lines = [
                {"message": {"role": "assistant", "content": self.replies.pop(0)}, "done": False},
                {"message": {"role": "assistant", "content": ""}, "done": True, "done_reason": "stop"},
            ]
            return httpx.Response(200, text="".join(json.dumps(line) + "\n" for line in lines))
        event = {"choices": [{"index": 0, "delta": {"content": self.replies.pop(0)}, "finish_reason": "stop"}]}
        return httpx.Response(200, text=f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n")


def controls(count, size, name=None):
    w, h = size
    return [
        dict(n=i + 1, role=("button", "link", "row")[i % 3], title=name.format(i) if name else NAMES[i % len(NAMES)],
             x=20 + (i % 6) * (w // 7), y=20 + (i // 6) * (h // 27), w=120, h=24)
        for i in range(count)
    ]  # fmt: skip


async def picture(ws, seq, size, color="white"):
    buf = BytesIO()
    Image.new("RGB", size, color).save(buf, "JPEG")
    await ws.send(HEADER.pack(1, 0.5, seq) + buf.getvalue())
    await send(ws, "media.frame.meta", seq=seq, display=7)


@asynccontextmanager
async def windows_app(model, count, size=MAXIMISED, name=None, vendor="ollama"):
    cfg = Config(provider=f"{vendor}:{model}", decider="local", stt="fake:search")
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
            listed = controls(count, size, name)
            await send(ws, "ax.elements", table="t1", frame_seq=17, frame=list(size), elements=listed)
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


@pytest.mark.parametrize(
    "count, name, first",
    [(100, None, "picture refused"), (150, None, "picture refused"), (150, LONG, "refused")],
)
def test_a_window_with_many_controls_works_with_a_model_that_has_little_room(monkeypatch, count, name, first):
    ollama = Ollama(monkeypatch, replies=["press #7\n", 'done "the mug is in the basket"\n'])

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", count, name=name) as (ws, _):
            return await ask(ws)

    ran, read = asyncio.run(run())
    assert read is None, read
    assert [c["line"] for c in ran][:1] == ["press #7"]
    # The model is told that the list was cut, so a missing button is not taken for "not there".
    assert ", more not listed)" not in ollama.texts[0] and ", more not listed)" in ollama.texts[1]
    # Refused once, then the first controls and a smaller picture, and so on to the end of the task.
    assert [outcome for outcome, *_ in ollama.asked] == [first] + ["taken"] * (len(ollama.asked) - 1)
    assert ollama.asked[0][1:] == (count, MAXIMISED)
    assert all(listed == 40 and max(size) == 1280 for _, listed, size in ollama.asked[1:])


@pytest.mark.parametrize("error", [LM_STUDIO, {"message": LM_STUDIO}])
def test_a_refusal_in_the_stream_counts_too(monkeypatch, error):
    model = Ollama(monkeypatch, replies=["press #7\n", 'done "ok"\n'])
    answer = model.answer

    def lm_studio(request):
        response = answer(request)
        if response.status_code == 200:
            return response
        return httpx.Response(200, text=f"event: error\ndata: {json.dumps({'error': error})}\n\n")

    c = httpx.AsyncClient(transport=httpx.MockTransport(lm_studio))
    monkeypatch.setattr(_http, "client", lambda base_url="": c)

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 150, name=LONG, vendor="lmstudio") as (ws, _):
            return await ask(ws)

    ran, read = asyncio.run(run())
    assert read is None, read
    assert [c["line"] for c in ran][:1] == ["press #7"]
    assert [outcome for outcome, *_ in model.asked][:2] == ["refused", "taken"]


def test_a_click_still_lands_where_the_model_points(monkeypatch):
    Ollama(monkeypatch, replies=["click 500 500\n", 'done "ok"\n'])

    async def run():
        async with windows_app("qwen3-vl:4b-instruct", 100) as (ws, _):
            return await ask(ws)

    ran, read = asyncio.run(run())
    target = ran[0]["target"]
    assert abs(target["x"] - 960) <= 2 and abs(target["y"] - 516) <= 2  # the middle of the window as the app sent it


@pytest.mark.parametrize("model", ["qwen3-vl:4b-instruct", "qwen2.5vl:3b"])
def test_when_even_less_does_not_fit_the_person_reads_what_to_change(monkeypatch, model):
    ollama = Ollama(monkeypatch, room=2048)

    async def run():
        async with windows_app(model, 150, name=LONG) as (ws, _):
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
    assert ollama.asked[0] == ("taken", 150, MAXIMISED)
    assert all(outcome == "taken" for outcome, *_ in ollama.asked)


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
        (LLAMA.format(6012, 4096), 400, True),
        ("input (6012 tokens) is larger than the max context size (4096 tokens). skipping", 400, True),
        ("This model's maximum context length is 4096 tokens. However, your prompt contains 6012 tokens", 400, True),
        ("The decoder prompt (length 6012) is longer than the maximum model length of 4096.", 400, True),
        ("The number of tokens to keep from the initial prompt is greater than the context length.", 400, True),
        (LM_STUDIO, 400, True),
        ("context length must be a positive number", 400, False),
        ("image exceeds the maximum size", 400, False),
        ("max_tokens is too large: 99999", 400, False),
        (OLLAMA, 500, False),
    ],
)
def test_only_a_request_that_does_not_fit_counts(words, status, expected):
    assert too_long(ProviderError(f"HTTP {status} from 127.0.0.1: {words}", status=status)) is expected
