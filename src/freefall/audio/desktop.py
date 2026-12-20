"""Only accept hands-free input on a known, unlocked desktop."""

from __future__ import annotations

import ctypes
from functools import cache
from sys import platform

DESKTOP_READOBJECTS = 0x0001
UOI_NAME = 2


@cache
def _user32() -> ctypes.CDLL:
    from ctypes import wintypes as w

    win_dll = getattr(ctypes, "WinDLL", None)
    if win_dll is None:
        raise OSError("Windows desktop API unavailable")
    user32 = win_dll("user32", use_last_error=True)
    user32.OpenInputDesktop.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    user32.OpenInputDesktop.restype = w.HANDLE
    user32.GetUserObjectInformationW.argtypes = [w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD, w.LPDWORD]
    user32.GetUserObjectInformationW.restype = w.BOOL
    user32.CloseDesktop.argtypes = [w.HANDLE]
    user32.CloseDesktop.restype = w.BOOL
    return user32


def _windows_unlocked() -> bool:
    from ctypes import wintypes as w

    user32 = _user32()
    desktop = user32.OpenInputDesktop(0, False, DESKTOP_READOBJECTS)
    if not desktop:
        return False
    try:
        name = ctypes.create_unicode_buffer(256)
        needed = w.DWORD()
        ok = user32.GetUserObjectInformationW(desktop, UOI_NAME, name, ctypes.sizeof(name), ctypes.byref(needed))
    finally:
        closed = user32.CloseDesktop(desktop)
    return bool(closed and ok and name.value.casefold() == "default")


def desktop_unlocked() -> bool:
    """Recheck the input desktop each time. Unknown state must stop listening."""
    try:
        if platform == "win32":
            return _windows_unlocked()
        if platform == "darwin":
            import Quartz

            session = Quartz.CGSessionCopyCurrentDictionary()
            # Quartz can omit the lock flag on an unlocked console. Both
            # positive session flags are still required in that case.
            return (
                session.get(Quartz.kCGSessionOnConsoleKey) == 1
                and session.get(Quartz.kCGSessionLoginDoneKey) == 1
                and session.get("CGSSessionScreenIsLocked", 0) == 0
            )
    except Exception:
        return False
    return False
