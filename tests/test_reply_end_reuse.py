"""A finished reply is read to its end, so the next planner turn reuses the connection.

A connection is kept for the next request only when the response on it was
read to its end. The adapters stopped at the reply's last event ([DONE],
message_stop, response.completed): the response stayed unread, the connection was closed, and
every planner turn opened a new one, with a TCP and a TLS handshake before
each request.

Local only: a TLS server on 127.0.0.1 with a certificate made here, and httpx
mock transports. No provider is contacted.
"""

import asyncio
import datetime
import ipaddress
import json
import ssl
import time

import httpx
import pytest

from freefall.providers import _http, openai_responses
from freefall.providers.anthropic import AnthropicProvider
from freefall.providers.base import Message
from freefall.providers.openai_compatible import OpenAICompatibleProvider
from freefall.providers.openai_responses import OpenAIResponses

ASK = [Message("user", "hello")]


def chat(*texts: str) -> list[bytes]:
    """A Chat Completions reply, one SSE event per text, then [DONE]."""
    events = [{"choices": [{"delta": {"content": t}}]} for t in texts]
    events.append({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}})
    return [f"data: {json.dumps(e)}\n\n".encode() for e in events] + [b"data: [DONE]\n\n"]


def messages(*texts: str) -> list[bytes]:
    """An Anthropic Messages reply, ending with message_stop."""
    events = [{"type": "message_start", "message": {"usage": {"input_tokens": 7}}}]
    events += [{"type": "content_block_delta", "delta": {"type": "text_delta", "text": t}} for t in texts]
    events += [{"type": "message_delta", "usage": {"output_tokens": 3}}, {"type": "message_stop"}]
    return [f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode() for e in events]


def responses(*texts: str) -> list[bytes]:
    """An OpenAI Responses reply, ending with response.completed."""
    events = [{"type": "response.output_text.delta", "delta": t} for t in texts]
    events.append({"type": "response.completed", "response": {"usage": {"input_tokens": 7, "output_tokens": 3}}})
    return [f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode() for e in events]


ADAPTERS = {
    "openrouter": (lambda url: OpenAICompatibleProvider("m", "k", url, vendor="openrouter"), chat),
    "anthropic": (lambda url: AnthropicProvider("m", "k", url), messages),
    "openai": (lambda url: OpenAIResponses("m", api_key="k", base_url=url), responses),
}


@pytest.fixture(autouse=True)
def no_memory():
    _http._no_reply_end.clear()
    yield
    _http._no_reply_end.clear()


# ------------------------------------------------------------ a real TLS server


def certificate(folder):
    """A certificate for 127.0.0.1, made for this test and trusted only by it."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import NameOID

    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "127.0.0.1")])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(hours=1))
        .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]), critical=False)
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
        .sign(key, hashes.SHA256())
    )
    cert_file, key_file = folder / "cert.pem", folder / "key.pem"
    cert_file.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    key_file.write_bytes(
        key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    )
    server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server.load_cert_chain(cert_file, key_file)
    return server, ssl.create_default_context(cafile=str(cert_file))


class Server:
    """HTTP/1.1 keep-alive: every request gets `reply` as a chunked event stream."""

    def __init__(self, reply: list[bytes]):
        self.reply = reply
        self.connections = 0
        self.requests = 0

    async def serve(self, reader, writer):
        self.connections += 1
        try:
            while True:
                head = await reader.readuntil(b"\r\n\r\n")
                length = next(
                    int(line.split(b":")[1])
                    for line in head.split(b"\r\n")
                    if line.lower().startswith(b"content-length")
                )
                await reader.readexactly(length)
                self.requests += 1
                writer.write(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n"
                )
                for chunk in self.reply:
                    writer.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                    await writer.drain()
                writer.write(b"0\r\n\r\n")
                await writer.drain()
        except (asyncio.IncompleteReadError, ConnectionError, ssl.SSLError):
            pass
        finally:
            writer.close()


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_planner_turns_share_one_connection(tmp_path, adapter):
    make, reply = ADAPTERS[adapter]
    server_tls, client_tls = certificate(tmp_path)
    server = Server(reply("click 10 20\n", 'done "ok"'))

    async def turns(count):
        listener = await asyncio.start_server(server.serve, "127.0.0.1", 0, ssl=server_tls)
        base = f"https://127.0.0.1:{listener.sockets[0].getsockname()[1]}/v1"
        # The pooled client as client() builds it, trusting the test's certificate.
        _http._clients[base] = (
            asyncio.get_running_loop(),
            httpx.AsyncClient(timeout=_http.DEFAULT_TIMEOUT, verify=client_tls, trust_env=False),
        )
        provider = make(base)
        try:
            return [[s async for s in provider.stream(ASK)] for _ in range(count)]
        finally:
            await _http.aclose_all()
            listener.close()
            await listener.wait_closed()

    assert asyncio.run(turns(4)) == [["click 10 20\n", 'done "ok"']] * 4
    assert server.requests == 4
    assert server.connections == 1  # was one per turn


# ------------------------------------------------------- one reply at a time


class Reply(httpx.AsyncByteStream):
    """A response body that records how far it was read.

    `then` is what the server does after its last chunk: "end" the response,
    "hold" it open, or break the connection with an error."""

    def __init__(self, chunks: list[bytes], then="end"):
        self.chunks, self.then = chunks, then
        self.sent = 0  # chunks handed over
        self.asked_for_more = False  # the reader came back after the last chunk
        self.ended = False  # ... and saw the response end: the connection can be used again
        self.closed = False

    async def __aiter__(self):
        for chunk in self.chunks:
            self.sent += 1
            yield chunk
        self.asked_for_more = True
        if self.then == "hold":
            await asyncio.Event().wait()
        elif self.then != "end":
            raise self.then
        self.ended = True

    async def aclose(self):
        self.closed = True


def ask(monkeypatch, provider, replies: list[Reply], take=None, timeout=5.0) -> list[list[str]]:
    """Run one turn per reply; `take` stops each after that many pieces of text."""
    left = list(replies)

    async def run():
        transport = httpx.MockTransport(lambda _: httpx.Response(200, stream=left.pop(0)))
        async with httpx.AsyncClient(transport=transport) as client:
            for module in (_http, openai_responses):
                monkeypatch.setattr(module, "client", lambda base_url: client)
            out = []
            for _ in replies:
                stream, got = provider.stream(ASK), []
                async with asyncio.timeout(timeout):
                    async for text in stream:
                        got.append(text)
                        if take is not None and len(got) == take:
                            break
                    await stream.aclose()
                out.append(got)
            return out

    return asyncio.run(run())


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_the_reply_is_read_to_its_end_and_is_the_same_reply(monkeypatch, adapter):
    make, reply = ADAPTERS[adapter]
    provider = make("https://api.example.invalid/v1")
    body = Reply(reply("click 10 20\n", 'done "ok"'))
    assert ask(monkeypatch, provider, [body]) == [["click 10 20\n", 'done "ok"']]
    assert body.ended and body.closed
    assert (provider.timing.input_tokens, provider.timing.output_tokens) == (7, 3)
    assert provider.timing.done_at is not None


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_a_server_that_holds_the_end_back_is_waited_for_once(monkeypatch, adapter):
    make, reply = ADAPTERS[adapter]
    monkeypatch.setattr(_http, "REPLY_END_S", 0.05)
    provider = make("https://slow.example.invalid/v1")
    first, second, third = (Reply(reply("click 1 1\n"), then="hold") for _ in range(3))

    start = time.perf_counter()
    assert ask(monkeypatch, provider, [first, second]) == [["click 1 1\n"]] * 2
    assert time.perf_counter() - start < 2.0  # never the 60 s read timeout
    assert first.asked_for_more and not first.ended  # waited 0.05 s for the end, once
    assert not second.asked_for_more  # then left alone: the next turn does not wait at all

    # Another server is not affected, and this one is tried again later.
    other = Reply(reply("click 2 2\n"))
    assert ask(monkeypatch, make("https://api.example.invalid/v1"), [other]) == [["click 2 2\n"]]
    assert other.ended
    _http._no_reply_end.update({k: 0.0 for k in _http._no_reply_end})
    ask(monkeypatch, provider, [third])
    assert third.asked_for_more


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_a_local_http_server_is_read_as_before(monkeypatch, adapter):
    # No TLS handshake to save, and a local server may end its response late
    # (Nagle on loopback): nothing after the last event is read or waited for.
    make, reply = ADAPTERS[adapter]
    monkeypatch.setattr(_http, "REPLY_END_S", 30.0)
    body = Reply(reply("click 1 1\n"), then="hold")
    assert ask(monkeypatch, make("http://127.0.0.1:11434/v1"), [body]) == [["click 1 1\n"]]
    assert not body.asked_for_more and body.closed


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_a_connection_that_breaks_after_the_last_event_does_not_fail_the_reply(monkeypatch, adapter):
    make, reply = ADAPTERS[adapter]
    body = Reply(reply("click 1 1\n", 'done "ok"'), then=httpx.ReadError("connection reset"))
    assert ask(monkeypatch, make("https://api.example.invalid/v1"), [body]) == [["click 1 1\n", 'done "ok"']]
    assert body.asked_for_more and not body.ended
    assert _http._no_reply_end == {}  # a broken connection is not a slow server


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_stopping_mid_reply_reads_nothing_more(monkeypatch, adapter):
    # Esc or an interruption closes the stream after a piece of the reply.
    make, reply = ADAPTERS[adapter]
    monkeypatch.setattr(_http, "REPLY_END_S", 30.0)
    body = Reply(reply("click 1 1\n", "click 2 2\n", "click 3 3\n"), then="hold")
    assert ask(monkeypatch, make("https://api.example.invalid/v1"), [body], take=1) == [["click 1 1\n"]]
    assert body.sent < len(body.chunks) and not body.asked_for_more


@pytest.mark.parametrize("adapter", ADAPTERS)
def test_a_stop_during_the_wait_is_not_swallowed(monkeypatch, adapter):
    make, reply = ADAPTERS[adapter]
    monkeypatch.setattr(_http, "REPLY_END_S", 30.0)
    body = Reply(reply("click 1 1\n"), then="hold")

    async def run():
        transport = httpx.MockTransport(lambda _: httpx.Response(200, stream=body))
        async with httpx.AsyncClient(transport=transport) as client:
            for module in (_http, openai_responses):
                monkeypatch.setattr(module, "client", lambda base_url: client)

            async def turn():
                return [s async for s in make("https://api.example.invalid/v1").stream(ASK)]

            task = asyncio.create_task(turn())
            while not body.asked_for_more and not task.done():
                await asyncio.sleep(0.005)
            task.cancel()
            done, _ = await asyncio.wait([task], timeout=2.0)
            return bool(done) and task.cancelled()

    assert asyncio.run(run())
    assert _http._no_reply_end == {}
