"""Monitor names and enumeration positions can suggest the same display ID."""

import ctypes
import sys
from types import SimpleNamespace

import pytest

pytestmark = pytest.mark.skipif(sys.platform != "win32", reason="Win32 monitor structures")


@pytest.mark.parametrize(
    ("devices", "expected"),
    [
        (["Remote", r"\\.\DISPLAY1"], [3, 1]),
        ([r"\\.\DISPLAY2", ""], [2, 3]),
        (["", r"\\.\DISPLAY1", r"\\.\DISPLAY4"], [5, 1, 4]),
        ([r"\\.\DISPLAY1", "Virtual1", r"\\.\DISPLAY2"], [1, 4, 2]),
        ([r"\\.\DISPLAY12", "Remote", r"\\.\DISPLAY1"], [12, 2, 1]),
        (["", "Remote"], [1, 2]),
    ],
)
def test_monitor_ids_preserve_device_numbers(monkeypatch, devices, expected):
    from freefall.capture import displays_win as win

    def get_info(handle, ptr):
        info = ctypes.cast(ptr, ctypes.POINTER(win._MONITORINFOEXW)).contents
        info.szDevice = devices[handle - 1]
        info.dwFlags = win.MONITORINFOF_PRIMARY if handle == len(devices) else 0
        left = (handle - len(devices)) * 100
        info.rcMonitor.left = left
        info.rcMonitor.right = left + 100
        info.rcMonitor.bottom = 80
        return True

    def enumerate_monitors(_hdc, _clip, callback, data):
        return all(callback(handle, None, None, data) for handle in range(1, len(devices) + 1))

    fake = SimpleNamespace(EnumDisplayMonitors=enumerate_monitors, GetMonitorInfoW=get_info)
    monkeypatch.setattr(win, "user32", fake)
    monkeypatch.setattr(win, "ensure_dpi_aware", lambda: None)

    displays = win.list_displays()
    assert displays[0].is_main and displays[0].x == 0
    # The primary was enumerated last. Check each ID against its original rectangle.
    assert [(d.x, d.display_id) for d in sorted(displays, key=lambda d: d.x)] == [
        ((i + 1 - len(devices)) * 100, number) for i, number in enumerate(expected)
    ]
