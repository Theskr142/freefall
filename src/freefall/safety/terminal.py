"""Read an answer from the terminal without the keys typed before it.

Keys that reached the terminal before a prompt opened (the agent typing
while the terminal was in front, or the user typing ahead) wait in the
terminal's input buffer. Read as they are, a waiting `y` and Return would
answer the next confirmation without the user ever seeing it. Every
terminal prompt reads through `ask_line`, which discards them first.

A prompt can also carry a deadline, and `ask_line` enforces it itself. The
caller used to cancel the wait instead, which left the read running on the
terminal: it ate the answer typed for the next prompt, and the process could
not exit until it returned. Nothing here reads after its prompt is over.
"""

from __future__ import annotations

import os
import select
import sys
import threading
import time

# A held key repeats; never spin forever draining the Windows console.
_MAX_DRAIN = 65536
# A Windows console has no select: poll for a key at this interval.
_POLL_S = 0.02
# How often a wait that can be withdrawn looks at its cancellation.
_CANCEL_SLICE_S = 0.05

# Windows handle kinds, as GetFileType reports them.
_FILE_TYPE_CHAR = 2
_FILE_TYPE_PIPE = 3

# Bytes read from a terminal but not yet handed out, by file descriptor. One
# read returns a whole line, and a paste can carry two.
_pending: dict[int, bytes] = {}


class PromptCancelled(Exception):
    """The caller withdrew the prompt before an answer arrived. Nothing was read
    for it, so an answer typed now still belongs to the next prompt."""


def _fileno(stream) -> int | None:
    """The stream's file descriptor, or None for an in-memory stream."""
    try:
        return stream.fileno()
    except (AttributeError, OSError, ValueError):
        return None


def discard_typeahead(stream=None) -> None:
    """Discard the keys waiting in the terminal input buffer of `stream`
    (stdin by default). Does nothing when it is not a terminal: piped input
    is read as before. Raises when the flush fails, so the caller can refuse
    instead of reading keys that may have been typed before the prompt."""
    stream = sys.stdin if stream is None else stream
    if stream is None or not stream.isatty():
        return
    fd = _fileno(stream)
    if fd is not None:
        _pending.pop(fd, None)
    if sys.platform == "win32":
        import msvcrt

        for _ in range(_MAX_DRAIN):
            if not msvcrt.kbhit():
                return
            msvcrt.getwch()
        raise OSError("console input kept arriving while discarding it")
    import termios

    termios.tcflush(stream.fileno(), termios.TCIFLUSH)


def _write(text: str) -> None:
    out = sys.stdout
    if out is None:  # pythonw: nowhere to draw a prompt
        return
    out.write(text)
    out.flush()


def _wait_readable(fd: int, remaining: float, cancelled: threading.Event | None = None) -> bool:
    """Whether `fd` has something to read within `remaining` seconds. With
    `cancelled`, a wait that is withdrawn raises `PromptCancelled` instead of
    sitting out the rest of the deadline."""
    if sys.platform == "win32":
        return _wait_readable_windows(fd, remaining, cancelled)
    while True:
        slice_s = remaining if cancelled is None else min(remaining, _CANCEL_SLICE_S)
        ready, _, _ = select.select([fd], [], [], slice_s)
        if ready:
            return True
        if cancelled is not None and cancelled.is_set():
            raise PromptCancelled("the prompt was withdrawn")
        remaining -= slice_s
        if remaining <= 0:
            return False


def _wait_readable_windows(fd: int, remaining: float, cancelled: threading.Event | None = None) -> bool:
    """Whether a Windows pipe has something to read within `remaining` seconds.

    A pipe is not a socket, so select() cannot wait on it. Its read handle is
    not signalled for "bytes are here" either: WaitForSingleObject returns as
    soon as no read is pending, so the wait reports readable, and the read
    behind it then blocks on an empty pipe past the deadline. PeekNamedPipe
    answers the question that matters, how many bytes are waiting, so poll it
    until there are some or the deadline passes."""
    import ctypes
    import msvcrt
    from ctypes import wintypes

    kernel32 = ctypes.windll.kernel32
    get_file_type = kernel32.GetFileType
    get_file_type.argtypes = [wintypes.HANDLE]
    get_file_type.restype = wintypes.DWORD
    peek = kernel32.PeekNamedPipe
    peek.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.POINTER(wintypes.DWORD),
        ctypes.POINTER(wintypes.DWORD),
    ]
    peek.restype = wintypes.BOOL
    handle = wintypes.HANDLE(msvcrt.get_osfhandle(fd))
    if get_file_type(handle) != _FILE_TYPE_PIPE:
        # A NUL device or a disk file answers a read at once, with bytes or with
        # EOF, so there is nothing to wait for. Only a pipe can be empty while
        # its writer is still alive.
        return True
    deadline = time.monotonic() + max(0.0, remaining)
    while True:
        if cancelled is not None and cancelled.is_set():
            raise PromptCancelled("the prompt was withdrawn")
        available = wintypes.DWORD(0)
        if not peek(handle, None, 0, None, ctypes.byref(available), None):
            # Not a pipe, or a pipe with no other end left: let the read answer.
            # A closed pipe reads as EOF, which _read_fd reports as one.
            return True
        if available.value:
            return True
        left = deadline - time.monotonic()
        if left <= 0:
            return False
        time.sleep(min(_POLL_S, left))


def _read_fd(fd: int, deadline: float, encoding: str, cancelled: threading.Event | None = None) -> str:
    """One line from `fd`, giving up at `deadline`. Reads nothing after it."""
    buf = _pending.get(fd, b"")
    while b"\n" not in buf:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            _pending.pop(fd, None)
            raise TimeoutError("no answer before the prompt expired")
        if not _wait_readable(fd, remaining, cancelled):
            continue
        chunk = os.read(fd, 4096)
        if not chunk:  # the terminal or pipe closed: no answer is coming
            _pending.pop(fd, None)
            raise EOFError("the terminal closed before an answer")
        buf += chunk
    line, _, rest = buf.partition(b"\n")
    if rest:
        _pending[fd] = rest
    else:
        _pending.pop(fd, None)
    return line.decode(encoding, "replace").rstrip("\r")


def _read_console(deadline: float, cancelled: threading.Event | None = None) -> str:
    """One line from a Windows console, giving up at `deadline`. `getwch`
    does not echo, so the prompt echoes what it takes, as `input` does."""
    import msvcrt

    chars: list[str] = []
    while True:
        if cancelled is not None and cancelled.is_set():
            raise PromptCancelled("the prompt was withdrawn")
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("no answer before the prompt expired")
        if not msvcrt.kbhit():
            time.sleep(min(_POLL_S, remaining))
            continue
        ch = msvcrt.getwch()
        if ch in "\x00\xe0":  # an arrow or function key arrives as two codes
            msvcrt.getwch()
            continue
        if ch in "\r\n":
            _write("\n")
            return "".join(chars)
        if ch in "\x08\x7f":  # Backspace and Delete
            if chars:
                chars.pop()
                _write("\b \b")
            continue
        if ch == "\x03":  # Ctrl+C on a console does not raise on its own here
            raise KeyboardInterrupt
        chars.append(ch)
        _write(ch)


def _is_windows_console(stream) -> bool:
    """Whether this stream is a Windows console rather than some other character
    device. `isatty()` is not enough: Windows reports it for NUL too, and a
    prompt that took NUL for a console polled `kbhit()` to its deadline instead
    of reading the EOF that was waiting. GetFileType cannot tell them apart
    either, because both are character devices. GetConsoleMode can: it succeeds
    only for a console handle."""
    if sys.platform != "win32":
        return False
    fd = _fileno(stream)
    if fd is None:
        return False
    import ctypes
    import msvcrt
    from ctypes import wintypes

    try:
        kernel32 = ctypes.windll.kernel32
        get_console_mode = kernel32.GetConsoleMode
        get_console_mode.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        get_console_mode.restype = wintypes.BOOL
        handle = wintypes.HANDLE(msvcrt.get_osfhandle(fd))
    except (AttributeError, OSError):
        # No console API to ask, so treat it as something to read rather than
        # as a console to poll: polling a device that never has a key is the
        # failure this check exists to avoid.
        return False
    mode = wintypes.DWORD(0)
    return bool(get_console_mode(handle, ctypes.byref(mode)))


def _can_wait(stream) -> bool:
    """Whether this stream can be read with a deadline: a Windows console
    through msvcrt, a Windows pipe through its handle, anything else through
    select on its descriptor."""
    if stream is None:
        return False
    if sys.platform == "win32":
        return stream.isatty() or _fileno(stream) is not None
    return _fileno(stream) is not None


def _input_with_deadline(prompt: str, timeout: float, cancelled: threading.Event | None) -> str:
    """`input(prompt)` on a stream nothing can poll, with the deadline kept by
    waiting for it in slices and stopping at it. The read itself runs in a
    daemon thread: a thread cannot be killed, and the prompt must not hold the
    run open once its deadline has passed."""
    box: dict[str, object] = {}
    done = threading.Event()

    def run() -> None:
        try:
            box["answer"] = input(prompt)
        except BaseException as exc:  # noqa: BLE001 - handed back to the caller
            box["error"] = exc
        finally:
            done.set()

    threading.Thread(target=run, name="freefall-prompt", daemon=True).start()
    deadline = time.monotonic() + timeout
    while not done.wait(_CANCEL_SLICE_S):
        if cancelled is not None and cancelled.is_set():
            raise PromptCancelled("the prompt was withdrawn")
        if time.monotonic() >= deadline:
            raise TimeoutError("no answer before the prompt expired")
    if "error" in box:
        raise box["error"]  # type: ignore[misc]
    return str(box.get("answer", ""))


def ask_line(prompt: str, timeout: float | None = None, cancelled: threading.Event | None = None) -> str:
    """`input(prompt)` that never reads keys typed before the prompt opened.
    A failed flush raises, never returns an answer. With `timeout`, the
    prompt gives up after that many seconds and raises `TimeoutError`, and no
    read is left on the terminal or on a pipe. With `cancelled`, a withdrawn
    prompt stops waiting and raises `PromptCancelled`."""
    discard_typeahead()
    stream = sys.stdin
    if timeout is None:
        return input(prompt)
    console = _is_windows_console(stream)
    fd = _fileno(stream)
    if not _can_wait(stream) or (fd is None and not console):
        # Nothing here can be polled: keep the deadline around the read itself.
        return _input_with_deadline(prompt, timeout, cancelled)
    _write(prompt)
    deadline = time.monotonic() + timeout
    if console:
        return _read_console(deadline, cancelled)
    return _read_fd(fd, deadline, getattr(stream, "encoding", None) or "utf-8", cancelled)
