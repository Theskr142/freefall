"""Which window has the Windows foreground, for the CLI's live typing.

Read only: GetForegroundWindow returns a handle. Nothing here reads a
window's text or sends input. Executor.foreground uses it to stop a long
type line when another window takes the foreground between chunks.
"""

from __future__ import annotations

import ctypes
from typing import Any

_user32: Any = None


def _api() -> Any:
    global _user32
    if _user32 is None:
        user32 = ctypes.WinDLL("user32")
        user32.GetForegroundWindow.argtypes = []
        user32.GetForegroundWindow.restype = ctypes.c_void_p
        _user32 = user32
    return _user32


def foreground_hwnd() -> int:
    """The foreground window's handle, or 0 when there is none or the read
    fails. The executor compares handles: 0 after a window, or a window
    after 0, is a change."""
    try:
        return int(_api().GetForegroundWindow() or 0)
    except Exception:
        return 0
