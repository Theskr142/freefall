"""The Ollama on this computer is asked in its own form (/api/chat), where the picture and the text are one message. A
made-up server answers; no model, no network."""

import asyncio
import base64
import json

import httpx
import pytest

from freefall.config import Config
from freefall.providers import _http, base, get_provider
from freefall.types import Frame, Message

MESSAGES = [Message("system", "rules"), Message("user", "press the button")]
PICTURE = Frame(jpeg=b"\xff\xd8made-up", width=640, height=480, t=0.0, seq=1)


def lines(*events):
    return httpx.Response(200, text="".join(json.dumps(e) + "\n" for e in events))


def said(text, **end):
    return {"message": {"role": "assistant", "content": text}, "done": bool(end), **end}


def ask(monkeypatch, answer, spec="ollama:qwen3-vl:4b-instruct", cfg=None, images=(PICTURE,)):
    """What the provider yields, the requests it sent, the provider and its error."""
    sent = []

    def handler(request):
        sent.append((str(request.url), json.loads(request.content)))
        return answer(request)

    async def run():
        async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as c:
            monkeypatch.setattr(_http, "client", lambda base_url="": c)
            p = get_provider(spec, cfg or Config())
            text, error = "", None
            try:
                async for part in p.stream(MESSAGES, images=images, max_tokens=600):
                    text += part
            except base.ProviderError as exc:
                error = exc
            return text, sent, p, error

    return asyncio.run(run())


def v1(request):
    event = {"choices": [{"index": 0, "delta": {"content": "press #7\n"}, "finish_reason": "stop"}]}
    return httpx.Response(200, text=f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n")


def test_the_picture_and_the_text_are_one_message(monkeypatch):
    answer = lines(said("press "), said("#7\n"), said("", done_reason="stop", prompt_eval_count=900, eval_count=5))
    text, sent, p, error = ask(monkeypatch, lambda r: answer)
    assert (text, error) == ("press #7\n", None)
    ((url, body),) = sent
    assert url.endswith(":11434/api/chat")
    assert body["messages"] == [
        {"role": "system", "content": "rules"},
        {"role": "user", "content": "press the button", "images": [base64.b64encode(PICTURE.jpeg).decode()]},
    ]
    assert body["truncate"] is False and body["think"] is False
    assert body["options"]["num_predict"] == 600
    assert (p.timing.input_tokens, p.timing.output_tokens, p.timing.truncated) == (900, 5, False)
    assert p.timing.headers_at and p.timing.first_token_at and p.timing.done_at


def test_a_turn_without_a_picture_has_no_images(monkeypatch):
    _, sent, _, error = ask(monkeypatch, lambda r: lines(said("ok", done_reason="stop")), images=())
    assert error is None and "images" not in sent[0][1]["messages"][-1]


def test_an_answer_cut_at_its_limit_is_marked(monkeypatch):
    text, _, p, _ = ask(monkeypatch, lambda r: lines(said("press #"), said("", done_reason="length")))
    assert text == "press #" and p.timing.truncated


def test_a_refusal_is_said_with_its_status(monkeypatch):
    words = "request (5260 tokens) exceeds the available context size (4096 tokens), try increasing it"
    text, sent, _, error = ask(monkeypatch, lambda r: httpx.Response(400, json={"error": words}))
    assert text == "" and len(sent) == 1
    assert error.status == 400 and words in str(error) and base.too_long(error)


def test_an_error_after_the_first_words_ends_the_reply(monkeypatch):
    text, sent, _, error = ask(monkeypatch, lambda r: lines(said("press "), {"error": "model runner has stopped"}))
    assert text == "press " and len(sent) == 1 and "model runner has stopped" in str(error)


def test_a_server_that_says_nothing_is_an_error(monkeypatch):
    _, _, _, error = ask(monkeypatch, lambda r: httpx.Response(200, text=""))
    assert "sent no answer" in str(error)


def test_a_server_without_ollamas_form_is_asked_the_other_way(monkeypatch):
    text, sent, _, error = ask(
        monkeypatch, lambda r: v1(r) if r.url.path.startswith("/v1") else httpx.Response(404, text="not found")
    )
    assert (text, error) == ("press #7\n", None)
    assert [url.rsplit(":11434", 1)[1] for url, _ in sent] == ["/api/chat", "/v1/chat/completions"]


def test_a_model_that_is_not_pulled_still_says_what_to_do(monkeypatch):
    _, _, _, error = ask(monkeypatch, lambda r: httpx.Response(404, json={"error": "model 'x' not found"}))
    assert error.status == 404 and "Pick a model the server has" in str(error)


@pytest.mark.parametrize(
    "spec, url",
    [
        ("ollama:m", "http://127.0.0.1:12345/v1"),  # a gateway in front of Ollama
        ("ollama:m", "https://gpu-box.lan:11434/v1"),
        ("lmstudio:m", ""),
    ],
)
def test_other_servers_are_asked_as_before(monkeypatch, spec, url):
    cfg = Config()
    if url:
        cfg.base_urls["ollama"] = url
    text, sent, _, error = ask(monkeypatch, v1, spec, cfg)
    assert (text, error) == ("press #7\n", None)
    assert [u.endswith("/v1/chat/completions") for u, _ in sent] == [True]


def test_a_model_that_may_think_is_asked_as_before(monkeypatch):
    _, sent, _, _ = ask(monkeypatch, v1, cfg=Config(ollama={"think": True}))
    assert sent[0][0].endswith("/v1/chat/completions")
