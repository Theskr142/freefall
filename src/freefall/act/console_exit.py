"""Let go of held input when a Windows console run ends without Ctrl+C.

Closing the console window or the terminal tab, Ctrl+Break, logoff and
shutdown end a console process without running Python's `finally` blocks:
Windows calls the console control handlers on a thread of their own and then
ends the process. Ctrl+C is different: Python turns it into KeyboardInterrupt
and the run's own cleanup lets go. Without a handler, keys and buttons the run
held down stay down in Windows after the process is gone.

ctypes only, and nothing happens on other platforms.
"""

from __future__ import annotations

import ctypes
import sys
import threading
from typing import Callable

from .events import HeldState, OSEvent, release_all

CTRL_C_EVENT = 0
CTRL_BREAK_EVENT = 1
CTRL_CLOSE_EVENT = 2
CTRL_LOGOFF_EVENT = 5
CTRL_SHUTDOWN_EVENT = 6

REASONS = {
    CTRL_BREAK_EVENT: "Ctrl+Break",
    CTRL_CLOSE_EVENT: "console closed",
    CTRL_LOGOFF_EVENT: "logoff",
    CTRL_SHUTDOWN_EVENT: "shutdown",
}

# How long the handler waits for a post already under way on the run's thread,
# well inside the five seconds Windows gives a handler after a close. A post
# that takes longer is still let go: the gate counts a press from the moment it
# starts.
POST_WAIT_S = 2.0

_HANDLER_ROUTINE = getattr(ctypes, "WINFUNCTYPE", ctypes.CFUNCTYPE)(ctypes.c_int, ctypes.c_ulong)


class _Gate:
    """The input backend as the run sees it: every post goes through
    `ConsoleExitRelease`; everything else is the backend's own."""

    def __init__(self, backend, owner: ConsoleExitRelease):
        self._backend = backend
        self._owner = owner

    def post(self, ev: OSEvent) -> None:
        self._owner._post(self._backend, ev)

    def __getattr__(self, name):
        return getattr(self._backend, name)


class ConsoleExitRelease:
    """While started, a console end other than Ctrl+C stops the run and lets go
    of held input before Windows ends the process. `release` is the run's own
    cleanup call; the handler and the run's `finally` share it under one lock,
    so a key is let go once even when both run.

    With the run's input backend behind `gate`, posts share that lock too: the
    handler waits for a post already under way, then only the handler posts,
    and it lets go of every press the gate let through, whether or not the run
    had counted it as held yet."""

    def __init__(
        self,
        release: Callable[[], object],
        stop: Callable[[str], object],
        kernel32=None,
        post_wait_s: float = POST_WAIT_S,
    ):
        self._release = release
        self._stop = stop
        self._lock = threading.RLock()
        self._kernel32 = kernel32
        self._post_wait_s = post_wait_s
        self._routine = None
        self._backend = None
        self._down = HeldState()
        self._ending: int | None = None  # the handler's thread, once a console end began

    def gate(self, backend):
        """Wrap the run's input backend so its posts pass through here."""
        self._backend = backend
        return _Gate(backend, self)

    def _post(self, backend, ev: OSEvent) -> None:
        if threading.get_ident() == self._ending:
            # The handler letting go. It may have stopped waiting for a post
            # that never returned, so it does not wait for the lock again.
            self._count(ev)
            backend.post(ev)
            return
        with self._lock:
            if self._ending is not None:
                return  # the run is ending: only the handler lets go
            self._count(ev)
            backend.post(ev)

    def _count(self, ev: OSEvent) -> None:
        # Counted before the post: once a press may have reached Windows, it is
        # let go.
        if ev.kind == "key_down" and ev.key and ev.key not in self._down.keys:
            self._down.keys.append(ev.key)
        elif ev.kind == "key_up" and ev.key in self._down.keys:
            self._down.keys.remove(ev.key)
        elif ev.kind == "mouse_down":
            self._down.button = ev.button
        elif ev.kind == "mouse_up":
            self._down.button = None

    def start(self) -> ConsoleExitRelease:
        if self._kernel32 is None:
            if sys.platform != "win32":
                return self
            self._kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        routine = _HANDLER_ROUTINE(self._on_event)
        if self._kernel32.SetConsoleCtrlHandler(routine, True):
            self._routine = routine  # Windows holds only the pointer: keep it alive
        return self

    def release(self) -> None:
        with self._lock:
            self._release()

    def close(self) -> None:
        routine, self._routine = self._routine, None
        if routine is not None:
            self._kernel32.SetConsoleCtrlHandler(routine, False)

    def _on_event(self, ctrl_type: int) -> int:
        reason = REASONS.get(ctrl_type)
        if reason is None:
            return 0  # Ctrl+C: Python's own handler raises KeyboardInterrupt
        # Stop first so the run posts nothing new, wait for a post already under
        # way, then let go. Nothing here may keep Windows from ending the process.
        try:
            self._stop(reason)
        except Exception:
            pass
        held = self._lock.acquire(timeout=self._post_wait_s)
        try:
            self._ending = threading.get_ident()
            try:
                self._release()
            except Exception:
                pass
            self._let_go_of_the_rest()
        finally:
            if held:
                self._lock.release()
        return 0  # the next handler ends the process, as before

    def _let_go_of_the_rest(self) -> None:
        """Presses the gate let through that the run's own release missed,
        such as a key whose post was still returning when the console closed."""
        if self._backend is None:
            return
        try:
            evs = release_all(self._down)
        except Exception:
            return
        for ev in evs:
            try:
                self._backend.post(ev)
            except Exception:
                pass
