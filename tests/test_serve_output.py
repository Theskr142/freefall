"""Startup diagnostics must survive a redirected Windows log."""

import socket
from contextlib import redirect_stderr, redirect_stdout
from io import BytesIO, TextIOWrapper
from types import SimpleNamespace

import pytest

from freefall import cli, server
from freefall.config import Config


@pytest.fixture
def cfg(monkeypatch):
    cfg = Config(provider="fake:demo", decider="local", stt="fake")
    monkeypatch.delenv("FREEFALL_EXIT_WITH_APP", raising=False)
    monkeypatch.setattr(cli, "load_config", lambda *_: cfg)
    monkeypatch.setattr(server, "serve", lambda *_: pytest.fail("unexpected server start"))
    return cfg


@pytest.mark.parametrize("encoding, shown", [("cp1252", r"café-\u6771\u4eac"), ("utf-8", "café-東京")])
def test_serve_flushes_startup_lines_before_listening(monkeypatch, cfg, encoding, shown):
    name = "café-東京"
    prefix = rf"C:\{name}\venv"
    interpreter = cli.interpreter_line(rf"{prefix}\Scripts\python.exe", prefix, r"C:\Python")
    monkeypatch.setattr(cli, "interpreter_line", lambda: interpreter)
    cfg.provider = f"fake:{name}"
    cfg.stt = f"whisper-local:{name}"
    monkeypatch.setenv("FREEFALL_WHISPER_LOCAL_BASE_URL", "http://127.0.0.1:8178/v1")
    cfg.pointer = "dexter"
    cfg.dexter_url = f"wss://{name}.example/ws"
    buf = BytesIO()
    calls = []

    async def fake_serve(host, port, config, *, on_ready):
        calls.append((config.provider, config.stt, config.dexter_url))
        on_ready(port)
        # A real server may never return, so the messages must already be visible.
        log = buf.getvalue().decode(encoding)
        assert rf"C:\{shown}\venv\Scripts\python.exe" in log
        assert f"whisper-local:{shown}" in log
        assert f"wss://{shown}.example/ws" in log
        assert f"provider=fake:{shown}" in log

    monkeypatch.setattr(server, "serve", fake_serve)
    with TextIOWrapper(buf, encoding=encoding) as out, redirect_stdout(out):
        assert cli.main(["serve"]) == 0
        assert out.errors == "strict"
    assert calls == [(f"fake:{name}", f"whisper-local:{name}", f"wss://{name}.example/ws")]


def test_serve_reports_invalid_pointer_on_redirected_stderr(cfg):
    cfg.pointer = "未知"
    buf = BytesIO()
    with TextIOWrapper(buf, encoding="cp1252") as err, redirect_stderr(err):
        assert cli.main(["serve"]) == 2
        assert r"unknown pointer '\u672a\u77e5'" in buf.getvalue().decode("cp1252")


def test_serve_flushes_errors_when_the_stream_has_no_encoding_attribute(cfg):
    cfg.pointer = "未知"
    buf = BytesIO()
    with TextIOWrapper(buf, encoding="ascii") as err:
        with redirect_stderr(SimpleNamespace(write=err.write, flush=err.flush)):
            assert cli.main(["serve"]) == 2
        assert rb"unknown pointer '\u672a\u77e5'" in buf.getvalue()


def test_serve_escapes_provider_and_speech_notes_on_redirected_stdout(monkeypatch, cfg):
    from freefall.audio import local_speech

    cfg.provider_note = "provider \u6771"
    monkeypatch.setattr(local_speech, "is_local", lambda _: True)
    preloaded = []

    def preload(spec, *, on_problem):
        preloaded.append(spec)
        on_problem("missing \u4eac")

    monkeypatch.setattr(local_speech, "preload", preload)
    buf = BytesIO()
    with TextIOWrapper(buf, encoding="cp1252") as out, redirect_stdout(out):
        assert cli.main(["serve", "--port", "65536"]) == 2
        log = buf.getvalue().decode("cp1252")
        assert r"note: provider \u6771" in log
        assert r"push to talk will not work yet. missing \u4eac" in log
        assert "brain listening" not in log
    assert preloaded == ["fake"]


def test_serve_escapes_host_error_without_changing_host(monkeypatch, cfg):
    async def unresolved(host, port, config, *, on_ready):
        assert host == "\u6771.invalid"
        raise socket.gaierror(-2, "unknown \u4eac")

    monkeypatch.setattr(server, "serve", unresolved)
    buf = BytesIO()
    with TextIOWrapper(buf, encoding="cp1252") as err, redirect_stderr(err):
        assert cli.main(["serve", "--host", "\u6771.invalid", "--port", "8765"]) == 2
        assert r"cannot listen on \u6771.invalid:8765: unknown \u4eac" in buf.getvalue().decode("cp1252")
        assert err.errors == "strict"
