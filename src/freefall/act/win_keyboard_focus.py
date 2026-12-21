"""The focused text control on Windows, for the CLI's safety gate (#1260).

Space, Return and typed text with a space press whatever has keyboard focus,
so the gate asks before them when it cannot name the focused element. The
server path gets focus from the client's reports; the CLI had nothing, so on
Windows every spaced `type` asked. This reads the focused window of the app
in front with GetGUIThreadInfo and names it only when it is a classic Edit or
RichEdit text control. Anything else, and anything uncertain, is None and
the gate still asks.

Never named:
- a password edit (ES_PASSWORD, or a password character set);
- a control outside the app in front, the console the CLI runs in, or this
  process (after a terminal confirmation the terminal is in front);
- focus read too soon after a line that may have moved it (`focused_brain`);
- an edit whose window caption would let Return through the gate's Return
  floor (a browser address bar's name): Return in a classic Edit still asks;
- an edit while its thread has a menu open (the menu bar after Alt, a
  context menu, the system menu) or is moving or sizing a window: the edit
  keeps focus, but typed letters pick menu items (`keyboard_target`).

The edit's own text is never read: for an Edit, the window text is what was
typed into it. Its name is the caption of the window it is in.

A line checked against a named edit gets a final focus check. The gate checks a
line before it runs, and the risk check can take a second, so focus may move
in between (a chat window comes forward). Right before the line is sent, the
edit must still be eligible, in the same foreground window and with the same
keyboard focus. Otherwise the line is refused and nothing is sent
(`focused_brain`). Lines planned after one that may move focus (a click) are
never named, so they are not checked this way.

ctypes and user32 only, loaded on first use. Imported on every platform;
`focused_brain` changes nothing off Windows.
"""

from __future__ import annotations

import os
import sys
import time
from typing import Protocol

# The server's rule (server/dispatch.py FOCUS_REPORT_LAG_S): focus read this
# long after a line that may have moved it reflects that line.
FOCUS_REPORT_LAG_S = 1.2

# Classic Win32 text controls, by window class, compared casefolded. Edit is
# the system edit control; the RichEdit classes are its rich-text versions
# (riched20.dll, msftedit.dll; RichEditD2DPT is the one Notepad on Windows 11
# is reported to use).
TEXT_CLASSES = frozenset(
    c.casefold() for c in ("Edit", "RichEdit", "RichEdit20A", "RichEdit20W", "RICHEDIT50W", "RichEditD2DPT")
)
DIALOG_CLASS = "#32770"

ES_MULTILINE = 0x0004
ES_PASSWORD = 0x0020
GWL_STYLE = -16
GA_ROOT = 2
EM_GETPASSWORDCHAR = 0x00D2
SMTO_ABORTIFHUNG = 0x0002
SEND_TIMEOUT_MS = 100
MAX_CAPTION = 200

# GUITHREADINFO.flags: the thread is moving or sizing a window, or has a menu
# open (any menu, the system menu, a popup or context menu).
GUI_INMOVESIZE = 0x0002
GUI_INMENUMODE = 0x0004
GUI_SYSTEMMENUMODE = 0x0008
GUI_POPUPMENUMODE = 0x0010
MENU_OR_MOVE = GUI_INMOVESIZE | GUI_INMENUMODE | GUI_SYSTEMMENUMODE | GUI_POPUPMENUMODE


def keyboard_target(flags: int, focus: int, menu_owner: int) -> int:
    """The window typed keys reach, from GUITHREADINFO: its hwndFocus, or 0
    while a menu is open or a window is moved or sized. Then the focused
    window keeps focus, but letters pick menu items by their mnemonic."""
    if flags & MENU_OR_MOVE or menu_owner:
        return 0
    return focus


class Win32(Protocol):
    """The user32 calls `focused_text_control` makes (fakes in tests)."""

    def foreground(self) -> int: ...

    def thread_pid(self, hwnd: int) -> tuple[int, int]: ...

    def focus_of(self, thread: int) -> int: ...

    def root(self, hwnd: int) -> int: ...

    def class_name(self, hwnd: int) -> str: ...

    def caption(self, hwnd: int) -> str: ...

    def style(self, hwnd: int) -> int: ...

    def password_char(self, hwnd: int) -> int | None: ...

    def console(self) -> int: ...


def focused_text_control(api: Win32, own_pid: int | None = None) -> dict | None:
    """The focused control of the app in front as a gate element, {role,
    title, dialog?}, when it is a plain classic text control; else None."""
    found = _focused_edit(api, own_pid)
    return found[0] if found else None


def _focused_edit(
    api: Win32, own_pid: int | None = None, expected: tuple[int, int] | None = None
) -> tuple[dict, tuple[int, int]] | None:
    """Keep the handles of the very edit we inspected, outside the gate element."""
    own_pid = os.getpid() if own_pid is None else own_pid
    front = api.foreground()
    if not front or front == api.console():
        return None
    thread, pid = api.thread_pid(front)
    if not thread or not pid or pid == own_pid:
        return None
    hwnd = api.focus_of(thread)
    if not hwnd or hwnd == front or (expected is not None and (front, hwnd) != expected):
        return None
    if api.thread_pid(hwnd)[1] != pid or api.root(hwnd) != front:
        return None
    if api.class_name(hwnd).casefold() not in TEXT_CLASSES:
        return None
    style = api.style(hwnd)
    if style & ES_PASSWORD or api.password_char(hwnd) != 0:
        return None  # a password field, or one that could not be asked
    # Even the root can be an Edit. Never ask one for its window text.
    root_class = api.class_name(front)
    if not root_class or root_class.casefold() in TEXT_CLASSES:
        return None
    el = {"role": "document" if style & ES_MULTILINE else "field"}
    caption = " ".join(api.caption(front).split())[:MAX_CAPTION]
    if caption:
        el["title"] = caption
        if root_class == DIALOG_CLASS:
            el["dialog"] = caption
    from ..safety.gate import return_may_send

    if not return_may_send(el):
        # The caption is the window's, not the edit's: a window titled like
        # an address bar must not exempt Return from the gate's floor.
        return None
    return el, (front, hwnd)


class User32:
    """The real calls, through ctypes."""

    def __init__(self) -> None:
        import ctypes
        from ctypes import wintypes

        class GUITHREADINFO(ctypes.Structure):
            _fields_ = [
                ("cbSize", wintypes.DWORD),
                ("flags", wintypes.DWORD),
                ("hwndActive", wintypes.HWND),
                ("hwndFocus", wintypes.HWND),
                ("hwndCapture", wintypes.HWND),
                ("hwndMenuOwner", wintypes.HWND),
                ("hwndMoveSize", wintypes.HWND),
                ("hwndCaret", wintypes.HWND),
                ("rcCaret", wintypes.RECT),
            ]

        self._ct, self._wt, self._info = ctypes, wintypes, GUITHREADINFO
        u = ctypes.WinDLL("user32", use_last_error=True)
        u.GetForegroundWindow.restype = wintypes.HWND
        u.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        u.GetWindowThreadProcessId.restype = wintypes.DWORD
        u.GetGUIThreadInfo.argtypes = [wintypes.DWORD, ctypes.POINTER(GUITHREADINFO)]
        u.GetGUIThreadInfo.restype = wintypes.BOOL
        u.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
        u.GetAncestor.restype = wintypes.HWND
        u.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        u.GetClassNameW.restype = ctypes.c_int
        u.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        u.GetWindowTextW.restype = ctypes.c_int
        u.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
        u.GetWindowLongW.restype = wintypes.LONG
        u.SendMessageTimeoutW.argtypes = [
            wintypes.HWND,
            wintypes.UINT,
            wintypes.WPARAM,
            wintypes.LPARAM,
            wintypes.UINT,
            wintypes.UINT,
            ctypes.POINTER(ctypes.c_size_t),
        ]
        u.SendMessageTimeoutW.restype = ctypes.c_size_t
        k = ctypes.WinDLL("kernel32", use_last_error=True)
        k.GetConsoleWindow.restype = wintypes.HWND
        self._u, self._k = u, k

    @staticmethod
    def _int(hwnd) -> int:
        return int(hwnd or 0)

    def foreground(self) -> int:
        return self._int(self._u.GetForegroundWindow())

    def thread_pid(self, hwnd: int) -> tuple[int, int]:
        pid = self._wt.DWORD(0)
        thread = self._u.GetWindowThreadProcessId(hwnd, self._ct.byref(pid))
        return int(thread), int(pid.value)

    def focus_of(self, thread: int) -> int:
        info = self._info()
        info.cbSize = self._ct.sizeof(self._info)
        if not self._u.GetGUIThreadInfo(thread, self._ct.byref(info)):
            return 0
        return keyboard_target(int(info.flags), self._int(info.hwndFocus), self._int(info.hwndMenuOwner))

    def root(self, hwnd: int) -> int:
        return self._int(self._u.GetAncestor(hwnd, GA_ROOT))

    def class_name(self, hwnd: int) -> str:
        buf = self._ct.create_unicode_buffer(256)
        n = self._u.GetClassNameW(hwnd, buf, len(buf))
        return buf.value if n > 0 else ""

    def caption(self, hwnd: int) -> str:
        # Called on the top-level window only, never on the edit itself.
        buf = self._ct.create_unicode_buffer(MAX_CAPTION + 1)
        n = self._u.GetWindowTextW(hwnd, buf, len(buf))
        return buf.value if n > 0 else ""

    def style(self, hwnd: int) -> int:
        return int(self._u.GetWindowLongW(hwnd, GWL_STYLE)) & 0xFFFFFFFF

    def password_char(self, hwnd: int) -> int | None:
        """EM_GETPASSWORDCHAR: 0 for a plain edit; None when it did not answer."""
        out = self._ct.c_size_t(0)
        ok = self._u.SendMessageTimeoutW(
            hwnd, EM_GETPASSWORDCHAR, 0, 0, SMTO_ABORTIFHUNG, SEND_TIMEOUT_MS, self._ct.byref(out)
        )
        return int(out.value) if ok else None

    def console(self) -> int:
        return self._int(self._k.GetConsoleWindow())


_api: Win32 | None = None

# Why a keyboard line checked against a named edit was not sent.
FOCUS_MOVED = "keyboard focus moved after the line was checked; nothing was sent"


def keys_reach(api: Win32) -> tuple[int, int]:
    """(window in front, window its keys reach): `focus_of` its thread, 0
    while a menu is open. (0, 0) when no window is in front."""
    front = api.foreground()
    if not front:
        return 0, 0
    thread, _pid = api.thread_pid(front)
    focus = api.focus_of(thread) if thread else 0
    # The old thread can still report its edit after losing the foreground.
    return (front, focus) if api.foreground() == front else (0, 0)


def _user32() -> Win32:
    global _api
    if _api is None:
        _api = User32()
    return _api


def read_focus_at(expected: tuple[int, int] | None = None) -> tuple[dict, tuple[int, int]] | None:
    """Check the inspected edit is still focused after reading its properties."""
    try:
        api = _user32()
        found = _focused_edit(api, expected=expected)
        if found is None or keys_reach(api) != found[1]:
            return None
        return found
    except Exception:
        return None


def read_focus() -> dict | None:
    """`focused_text_control` with the real calls; None if they fail."""
    found = read_focus_at()
    return found[0] if found else None


def focused_brain(base: type, platform: str | None = None) -> type:
    """On Windows, `base` (the brain loop) with `client_focus` read from the
    app in front; elsewhere `base` itself. `platform`: sys.platform."""
    if (platform or sys.platform) != "win32":
        return base

    class WindowsFocusBrain(base):  # type: ignore[misc, valid-type]
        # Where keys went when `client_focus` named an edit for the line
        # being planned. Then kept by id(line) until the line is sent or
        # dropped: streamed lines are planned before earlier ones run.
        _keys_read: tuple[int, int] | None = None

        def _keys_seen(self) -> dict:
            return vars(self).setdefault("_keys_seen_by_line", {})

        def client_focus(self) -> dict | None:
            """The focused classic text control of the app in front, read
            now. None while a terminal confirmation is open, while a line
            planned this turn may have moved focus, and until
            FOCUS_REPORT_LAG_S after one that ran."""
            if self._answering or self._client_stale or time.monotonic() < self._focus_moved_t + FOCUS_REPORT_LAG_S:
                return None
            found = read_focus_at()
            if found is None:
                return None
            el, self._keys_read = found
            return el

        def _plan(self, cmd):
            self._keys_read = None
            try:
                return super()._plan(cmd)
            finally:
                if self._keys_read is not None:
                    self._keys_seen()[id(cmd)] = (cmd, self._keys_read)
                self._keys_read = None

        def _not_run(self, cmd) -> None:
            self._keys_seen().pop(id(cmd), None)
            super()._not_run(cmd)

        async def _still_in_front(self, cmd) -> str | None:
            """Also: a line the gate checked against a named edit is sent
            only while the same window is in front and its keys still reach
            the same window; else FOCUS_MOVED."""
            err = await super()._still_in_front(cmd)
            seen = self._keys_seen().pop(id(cmd), None)
            if err or seen is None or seen[0] is not cmd:
                return err
            # The same edit can become a password field while the gate runs.
            if read_focus_at(expected=seen[1]) is not None:
                return None
            self._log("focus_moved_before_send", line=cmd.verb)
            self.print(f"  REFUSED {cmd.verb} line: {FOCUS_MOVED}")
            return FOCUS_MOVED

    return WindowsFocusBrain
