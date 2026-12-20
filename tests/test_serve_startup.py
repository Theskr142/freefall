"""Startup reporting with fake listeners only."""

import asyncio
import errno
import socket
import sys
from contextlib import asynccontextmanager
from types import SimpleNamespace

import pytest

from freefall import cli, server
from freefall.config import Config


@pytest.fixture
def run_serve(monkeypatch):
    monkeypatch.setattr(cli, "_config_from_args", lambda _: Config(provider="fake:demo", decider="local"))
    monkeypatch.setattr(cli, "serve_notes", lambda _: [])
    monkeypatch.delenv("FREEFALL_EXIT_WITH_APP", raising=False)
    monkeypatch.setattr(server, "take_owner_token", lambda: None)
    monkeypatch.setattr(sys, "platform", "win32")
    return lambda port=8799: cli.main(["serve", "--port", str(port)])


@pytest.mark.parametrize(
    ("code", "winerror", "hint"),
    [
        (errno.EACCES, 10013, "--port"),
        (errno.EACCES, None, "--port"),
        (10013, None, "--port"),
        (10049, None, "--host"),
        (errno.EADDRNOTAVAIL, None, "--host"),
        (errno.EINVAL, 10048, "already in use"),
        (10048, None, "already in use"),
    ],
)
def test_windows_bind_failure_is_not_ready(run_serve, monkeypatch, capsys, code, winerror, hint):
    async def failed(*args, **kwargs):
        error = OSError(code, "bind failed")
        if winerror is not None:
            error.winerror = winerror
        raise error

    monkeypatch.setattr(server, "serve", failed)
    assert run_serve() == 2
    output = capsys.readouterr()
    assert "brain listening" not in output.out
    assert "8799" in output.err and hint in output.err


def test_windows_control_file_error_is_not_a_port_error(run_serve, monkeypatch, capsys):
    async def failed(*args, **kwargs):
        raise PermissionError(errno.EACCES, "denied", "control.json")

    monkeypatch.setattr(server, "serve", failed)
    with pytest.raises(PermissionError, match="control.json"):
        run_serve()
    assert "brain listening" not in capsys.readouterr().out


def test_unresolved_host_keeps_the_address_error(run_serve, monkeypatch, capsys):
    async def failed(*args, **kwargs):
        raise socket.gaierror(socket.EAI_NONAME, "unknown host")

    monkeypatch.setattr(server, "serve", failed)
    assert run_serve() == 2
    output = capsys.readouterr()
    assert "brain listening" not in output.out
    assert "cannot listen on 127.0.0.1:8799: unknown host" in output.err


def test_access_error_after_startup_is_not_a_bind_failure(run_serve, monkeypatch, capsys):
    async def failed(host, port, cfg, *, on_ready):
        on_ready(port)
        raise PermissionError(errno.EACCES, "runtime failure")

    monkeypatch.setattr(server, "serve", failed)
    with pytest.raises(PermissionError, match="runtime failure"):
        run_serve()
    assert "denied access to port" not in capsys.readouterr().err


@pytest.mark.parametrize("port", [0, 8799])
def test_ready_after_both_listeners_start(run_serve, monkeypatch, capsys, port):
    events = []

    @asynccontextmanager
    async def websocket(*args, **kwargs):
        events.append("websocket")
        socket = SimpleNamespace(getsockname=lambda: ("127.0.0.1", 8799))
        yield SimpleNamespace(sockets=iter([socket]))

    @asynccontextmanager
    async def control():
        assert "brain listening" not in capsys.readouterr().out
        events.append("control")
        asyncio.get_running_loop().call_soon(asyncio.current_task().cancel)
        yield

    async def start_control(hub, path):
        assert path == "control-8799.json"
        return control()

    async def cancel_control(hub):
        events.append("cleanup")

    monkeypatch.setattr(server, "listen", websocket)
    monkeypatch.setattr(server, "socket_path", lambda p: f"control-{p}.json")
    monkeypatch.setattr(server, "_start_windows_control", start_control)
    monkeypatch.setattr(server.Hub, "cancel_control", cancel_control)
    with pytest.raises(asyncio.CancelledError):
        run_serve(port)
    assert events == ["websocket", "control", "cleanup"]
    assert capsys.readouterr().out.count("brain listening on ws://127.0.0.1:8799/v1/session") == 1
