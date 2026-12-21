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
import time

# A held key repeats; never spin forever draining the Windows console.
_MAX_DRAIN = 65536
# A Windows console has no select: poll for a key at this interval.
_POLL_S = 0.02

# Bytes read from a terminal but not yet handed out, by file descriptor. One
# read returns a whole line, and a paste can carry two.
_pending: dict[int, bytes] = {}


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


def _wait_readable(fd: int, remaining: float) -> bool:
    """Whether `fd` has something to read within `remaining` seconds."""
    if sys.platform == "win32":
        return _wait_readable_windows(fd, remaining)
    ready, _, _ = select.select([fd], [], [], remaining)
    return bool(ready)


def _wait_readable_windows(fd: int, remaining: float) -> bool:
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
    deadline = time.monotonic() + max(0.0, remaining)
    while True:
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


def _read_fd(fd: int, deadline: float, encoding: str) -> str:
    """One line from `fd`, giving up at `deadline`. Reads nothing after it."""
    buf = _pending.get(fd, b"")
    while b"\n" not in buf:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            _pending.pop(fd, None)
            raise TimeoutError("no answer before the prompt expired")
        if not _wait_readable(fd, remaining):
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


def _read_console(deadline: float) -> str:
    """One line from a Windows console, giving up at `deadline`. `getwch`
    does not echo, so the prompt echoes what it takes, as `input` does."""
    import msvcrt

    chars: list[str] = []
    while True:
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


def _can_wait(stream) -> bool:
    """Whether this stream can be read with a deadline: a Windows console
    through msvcrt, a Windows pipe through its handle, anything else through
    select on its descriptor."""
    if stream is None:
        return False
    if sys.platform == "win32":
        return stream.isatty() or _fileno(stream) is not None
    return _fileno(stream) is not None


def ask_line(prompt: str, timeout: float | None = None) -> str:
    """`input(prompt)` that never reads keys typed before the prompt opened.
    A failed flush raises, never returns an answer. With `timeout`, the
    prompt gives up after that many seconds and raises `TimeoutError`, and no
    read is left on the terminal or on a pipe."""
    discard_typeahead()
    stream = sys.stdin
    if timeout is None or not _can_wait(stream):
        return input(prompt)
    _write(prompt)
    deadline = time.monotonic() + timeout
    if sys.platform == "win32" and stream.isatty():
        return _read_console(deadline)
    return _read_fd(_fileno(stream), deadline, getattr(stream, "encoding", None) or "utf-8")
