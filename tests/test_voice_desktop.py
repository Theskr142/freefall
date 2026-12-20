"""Desktop checks use simulated input desktops and console sessions only."""

import ctypes
import sys
from types import SimpleNamespace
from unittest.mock import Mock, call

import pytest

from freefall.audio import desktop


@pytest.fixture
def user32(monkeypatch):
    api = Mock()
    api.OpenInputDesktop.return_value = 0x100000001
    api.CloseDesktop.return_value = True
    monkeypatch.setattr(desktop, "platform", "win32")
    monkeypatch.setattr(desktop, "_user32", desktop._user32.__wrapped__)
    monkeypatch.setattr(ctypes, "WinDLL", lambda *args, **kwargs: api, raising=False)
    return api


def test_missing_windows_api_cannot_authorize_listening(user32, monkeypatch):
    monkeypatch.delattr(ctypes, "WinDLL")
    assert desktop.desktop_unlocked() is False
    user32.OpenInputDesktop.assert_not_called()


def test_input_desktop_checked_each_time(user32):
    names = iter(["Default", "Winlogon", "other", "default"])

    def read_name(handle, field, buf, size, needed):
        assert field == 2 and size == ctypes.sizeof(buf)
        buf.value = next(names)
        return True

    user32.GetUserObjectInformationW.side_effect = read_name
    assert [desktop.desktop_unlocked() for _ in range(4)] == [True, False, False, True]
    assert user32.OpenInputDesktop.call_args_list == [call(0, False, 1)] * 4
    assert user32.CloseDesktop.call_args_list == [call(0x100000001)] * 4


def test_inaccessible_input_desktop(user32):
    user32.OpenInputDesktop.return_value = None
    assert desktop.desktop_unlocked() is False
    user32.GetUserObjectInformationW.assert_not_called()
    user32.CloseDesktop.assert_not_called()


@pytest.mark.parametrize("query,close", [(False, True), (OSError("desktop changed"), True), (True, False)])
def test_desktop_api_failure_closes_handle(user32, query, close):
    def read_name(handle, field, buf, size, needed):
        buf.value = "Default"
        if isinstance(query, Exception):
            raise query
        return query

    user32.GetUserObjectInformationW.side_effect = read_name
    user32.CloseDesktop.return_value = close
    assert desktop.desktop_unlocked() is False
    user32.CloseDesktop.assert_called_once_with(0x100000001)


@pytest.mark.parametrize(
    "flags,expected",
    [
        ({"console": True, "logged_in": True}, True),
        ({"console": True, "logged_in": True, "CGSSessionScreenIsLocked": False}, True),
        ({"console": 1, "logged_in": 1, "CGSSessionScreenIsLocked": 0}, True),
        ({"console": True, "logged_in": True, "CGSSessionScreenIsLocked": True}, False),
        ({"console": True, "logged_in": True, "CGSSessionScreenIsLocked": None}, False),
        ({"console": True, "logged_in": True, "CGSSessionScreenIsLocked": "0"}, False),
        ({"console": False, "logged_in": True, "CGSSessionScreenIsLocked": False}, False),
        ({"console": True, "logged_in": False, "CGSSessionScreenIsLocked": False}, False),
        ({"logged_in": True, "CGSSessionScreenIsLocked": False}, False),
        ({"console": True, "CGSSessionScreenIsLocked": False}, False),
        ({"console": False, "logged_in": True}, False),
        ({"console": True, "logged_in": False}, False),
        ({"logged_in": True}, False),
        ({"console": True}, False),
        ({"console": "1", "logged_in": True}, False),
    ],
)
def test_mac_console_session(monkeypatch, flags, expected):
    quartz = SimpleNamespace(
        kCGSessionOnConsoleKey="console",
        kCGSessionLoginDoneKey="logged_in",
        CGSessionCopyCurrentDictionary=lambda: flags,
    )
    monkeypatch.setattr(desktop, "platform", "darwin")
    monkeypatch.setitem(sys.modules, "Quartz", quartz)
    assert desktop.desktop_unlocked() is expected


def test_unknown_desktop(monkeypatch):
    monkeypatch.setattr(desktop, "platform", "unsupported")
    assert desktop.desktop_unlocked() is False


def test_unavailable_console_session(monkeypatch):
    monkeypatch.setattr(desktop, "platform", "darwin")
    quartz = SimpleNamespace(CGSessionCopyCurrentDictionary=Mock(side_effect=[None, OSError("no session")]))
    monkeypatch.setitem(sys.modules, "Quartz", quartz)
    assert desktop.desktop_unlocked() is False
    assert desktop.desktop_unlocked() is False
