"""A sign-in page, a company filter or a proxy that answers in the model's place.

The task ended with "Re-enter the key" and a piece of HTML (a filter's 403 page), with
"HTTP 302 from ..." or with "407 Proxy Authentication Required", which say nothing about what
to do. Offline: the transport is a stand-in, the key is made up.
"""

import asyncio

import httpx
import pytest

from freefall.config import Config
from freefall.providers import _http, get_provider
from freefall.providers.base import Message, ProviderError, blip_delay, next_step

PAGE = b"\n<!DOCTYPE html><html><head><title>Blocked by your company</title></head></html>"
SPECS = ["openai:gpt-6-luna", "openrouter:made-up", "anthropic:claude-haiku-5-5", "gemini:gemini-made-up"]
KEY_STEP = "Re-enter the key in Settings > Models (or check the key variable for the command line)."
CERTIFICATE = "[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: self-signed certificate (_ssl.c:1010)"


def failed(monkeypatch, spec, answer):
    """The error of one model call that `answer` (a response, or an error to raise) met."""
    for name in ("OPENAI_API_KEY", "OPENROUTER_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY"):
        monkeypatch.setenv(name, "made-up-key-for-a-test")

    async def handle(self, request):
        if isinstance(answer, Exception):
            raise answer
        return httpx.Response(answer[0], content=answer[2], headers={"content-type": answer[1], "location": "/login"})

    monkeypatch.setattr(httpx.AsyncHTTPTransport, "handle_async_request", handle)

    async def ask():
        try:
            async for _ in get_provider(spec, Config()).stream([Message("user", "hi")]):
                pass
        finally:
            await _http.aclose_all()

    with pytest.raises(Exception) as error:
        asyncio.run(ask())
    return error.value


@pytest.mark.parametrize("spec", SPECS)
@pytest.mark.parametrize("status", [200, 302, 401, 403, 511])
def test_a_web_page_is_not_a_key_problem(monkeypatch, spec, status):
    exc = failed(monkeypatch, spec, (status, "text/html; charset=utf-8", PAGE))
    step = next_step(exc)
    assert step and step.startswith("A web page answered instead of the model. Open any website in your browser")
    assert "<" not in str(exc) and "Blocked by" not in str(exc)


@pytest.mark.parametrize("spec", SPECS)
def test_a_refused_key_still_asks_for_the_key(monkeypatch, spec):
    exc = failed(monkeypatch, spec, (401, "application/json", b'{"error": {"message": "Incorrect API key"}}'))
    assert next_step(exc) == KEY_STEP


@pytest.mark.parametrize("status", [502, 503])
def test_a_busy_servers_page_is_still_tried_again(monkeypatch, status):
    exc = failed(monkeypatch, SPECS[0], (status, "text/html", PAGE))
    assert next_step(exc) == "Try again in a minute or pick another model." and blip_delay(exc)


def test_a_page_at_a_wrong_address_is_not_blamed_on_the_network(monkeypatch):
    assert next_step(failed(monkeypatch, SPECS[0], (404, "text/html", PAGE))) is None


@pytest.mark.parametrize("status", [200, 302, 403])
def test_a_model_server_on_this_computer_is_not_the_network(monkeypatch, status):
    step = next_step(failed(monkeypatch, "lmstudio:made-up", (status, "text/html", PAGE)))
    assert step == (KEY_STEP if status == 403 else None)


def test_a_proxy_that_wants_a_name_and_password(monkeypatch):
    exc = failed(monkeypatch, SPECS[0], httpx.ProxyError("407 Proxy Authentication Required"))
    assert next_step(exc).startswith("Your network's proxy wants a name and password.")
    other = failed(monkeypatch, SPECS[0], httpx.ProxyError("502 Bad Gateway"))
    assert next_step(other) == "Check your connection or proxy, then try again."


def test_a_certificate_that_cannot_be_checked(monkeypatch):
    exc = failed(monkeypatch, SPECS[0], httpx.ConnectError(CERTIFICATE))
    step = next_step(exc)
    assert step.startswith("The secure connection could not be checked.") and "computer's date" in step
    refused = failed(monkeypatch, SPECS[0], httpx.ConnectError("All connection attempts failed"))
    assert next_step(refused) == "Check your connection or proxy, then try again."


def test_a_model_that_mentions_html_is_not_a_page():
    assert next_step(ProviderError("HTTP 403 from api.example: <b>no access</b> to this model")) == KEY_STEP
