"""Display enumeration and cursor position via Win32 (ctypes).

Coordinates are physical virtual-screen pixels with the origin at the primary
display's top-left, Y growing down. Secondary monitors to the left or above can
therefore have negative origins, matching Mapping's assumptions and mss's
capture rectangles.
"""

from __future__ import annotations

import ctypes
import re
import sys
from ctypes import wintypes
from itertools import count

from .._win32 import ensure_dpi_aware
from ..types import DisplayGeometry

if sys.platform != "win32":
    raise ImportError("Win32 display enumeration requires Windows")

MONITORINFOF_PRIMARY = 1

user32 = ctypes.WinDLL("user32", use_last_error=True)


class _MONITORINFOEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("rcMonitor", wintypes.RECT),
        ("rcWork", wintypes.RECT),
        ("dwFlags", wintypes.DWORD),
        ("szDevice", wintypes.WCHAR * 32),
    ]


_MONITORENUMPROC = ctypes.WINFUNCTYPE(
    wintypes.BOOL,
    wintypes.HMONITOR,
    wintypes.HDC,
    ctypes.POINTER(wintypes.RECT),
    wintypes.LPARAM,
)


user32.GetMonitorInfoW.argtypes = [wintypes.HMONITOR, ctypes.POINTER(_MONITORINFOEXW)]
user32.GetMonitorInfoW.restype = wintypes.BOOL
user32.EnumDisplayMonitors.argtypes = [wintypes.HDC, ctypes.POINTER(wintypes.RECT), _MONITORENUMPROC, wintypes.LPARAM]
user32.EnumDisplayMonitors.restype = wintypes.BOOL


def _display_number(device: str, fallback: int) -> int:
    """'\\\\.\\DISPLAY2' -> 2 (stable per monitor), else the supplied fallback."""
    match = re.search(r"(\d+)$", device or "")
    return int(match.group(1)) if match else fallback


def list_displays() -> list[DisplayGeometry]:
    ensure_dpi_aware()
    found: list[DisplayGeometry] = []
    info_error: int | None = None
    numbered: set[int] = set()

    def collect(hmonitor, _hdc, _rect, _lparam):
        nonlocal info_error
        info = _MONITORINFOEXW()
        info.cbSize = ctypes.sizeof(_MONITORINFOEXW)
        if not user32.GetMonitorInfoW(hmonitor, ctypes.byref(info)):
            # Skipping a monitor can change which screen a display index selects.
            info_error = ctypes.get_last_error()
            return False
        rect = info.rcMonitor
        number = _display_number(info.szDevice, 0)
        if number in numbered:
            number = 0
        numbered.add(number)
        found.append(
            DisplayGeometry(
                display_id=number,
                x=float(rect.left),
                y=float(rect.top),
                width_pt=float(rect.right - rect.left),
                height_pt=float(rect.bottom - rect.top),
                scale=1.0,
                is_main=bool(info.dwFlags & MONITORINFOF_PRIMARY),
            )
        )
        return True

    # Keep a reference to the callback for the duration of the call.
    callback = _MONITORENUMPROC(collect)
    ok = user32.EnumDisplayMonitors(None, None, callback, 0)
    if info_error is not None:
        raise OSError(info_error, "GetMonitorInfoW failed. Check your displays and try again.")
    if not ok:
        raise OSError(ctypes.get_last_error(), "EnumDisplayMonitors failed")
    # A later DISPLAY1 can claim the first monitor's fallback. Keep free
    # enumeration indices and put collisions beyond the range of all indices.
    spare = (n for n in count(len(found) + 1) if n not in numbered)
    for index, display in enumerate(found, 1):
        if not display.display_id:
            display.display_id = next(spare) if index in numbered else index
    found.sort(key=lambda d: (not d.is_main, d.x, d.y))
    return found


def cursor_position() -> tuple[float, float]:
    ensure_dpi_aware()
    point = wintypes.POINT()
    if not user32.GetCursorPos(ctypes.byref(point)):
        raise OSError(ctypes.get_last_error(), "GetCursorPos failed")
    return float(point.x), float(point.y)
