"""Cursor selection when the monitor layout changes between enumeration and lookup."""

from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from PIL import Image

from freefall import cli
from freefall.capture import backends, displays
from freefall.config import Config
from freefall.types import DisplayGeometry


@pytest.fixture
def screens(monkeypatch):
    main = DisplayGeometry(1, 0, 0, 1280, 720, scale=1, is_main=True)
    second = DisplayGeometry(2, -1280, -500, 1280, 720, scale=1)
    monkeypatch.setattr(displays, "sys", SimpleNamespace(platform="win32"))
    monkeypatch.setattr(displays, "list_displays", lambda: [main, second])
    monkeypatch.setattr(displays, "cursor_position", lambda: (-100, 500))
    return main, second


def test_windows_cursor_in_gap_refuses_default_capture(screens):
    with pytest.raises(RuntimeError, match="cursor"):
        displays.pick_display(0)


def test_bench_does_not_grab_another_screen(screens, monkeypatch, capsys):
    backend = Mock()
    backend.grab.return_value = Image.new("RGB", (16, 16))
    monkeypatch.setattr(backends, "make_backend", lambda *args: backend)
    monkeypatch.setattr(cli, "_config_from_args", lambda args: Config())

    status = cli.main(["bench", "capture", "-n", "1"])

    backend.grab.assert_not_called()
    assert status == 2
    assert "cursor" in capsys.readouterr().err


def test_explicit_display_ignores_cursor_gap(screens):
    main, second = screens
    assert displays.pick_display(1) is main
    assert displays.pick_display(2) is second


def test_windows_cursor_on_negative_coordinates(screens, monkeypatch):
    monkeypatch.setattr(displays, "cursor_position", lambda: (-100, -100))
    assert displays.pick_display() is screens[1]


def test_macos_keeps_main_display_fallback(screens, monkeypatch):
    monkeypatch.setattr(displays.sys, "platform", "darwin")
    assert displays.pick_display() is screens[0]
