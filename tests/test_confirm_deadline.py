"""A confirmation prompt owns the terminal only while it is open.

`terminal_confirm` used to run `input()` in a worker thread and cancel the
wait at its deadline. The cancelled read stayed on the terminal: the answer
typed for the next prompt went to the abandoned read instead, so the person
answering saw their `y` disappear, and the process could not exit until that
read returned. The prompt now carries its own deadline, stops reading when it
expires, and says why a line did not run.

Pseudo-terminals and pipes stand in for the user's terminal; no real app is
touched and nothing here waits on a person.
"""

from __future__ import annotations

import asyncio
import io
import os
import select
import subprocess
import sys
import threading
import time
import types

import pytest

from freefall.commands import parse_line
from freefall.safety import gate, terminal, terminal_confirm
from freefall.safety.gate import Verdict

posix_only = pytest.mark.skipif(sys.platform == "win32", reason="pseudo-terminals are POSIX")


@pytest.fixture
def tty(monkeypatch):
    """stdin and stdout on the slave side of a pty; yields a function the test
    calls to attach them, returning the master fd, the keyboard side the test
    types on."""
    master, slave = os.openpty()
    stdin = os.fdopen(slave, "r")
    stdout = os.fdopen(os.dup(slave), "w")

    def attach() -> int:
        monkeypatch.setattr(sys, "stdin", stdin)
        monkeypatch.setattr(sys, "stdout", stdout)
        return master

    yield attach
    monkeypatch.undo()
    stdin.close()
    stdout.close()
    os.close(master)


def answer_when_prompted(master: int, marker: bytes, reply: bytes) -> threading.Thread:
    """Type `reply` on the terminal once `marker` (the prompt) is on screen."""

    def run() -> None:
        seen = b""
        deadline = time.monotonic() + 10
        try:
            while marker not in seen and time.monotonic() < deadline:
                ready, _, _ = select.select([master], [], [], 0.1)
                if ready:
                    seen += os.read(master, 1024)
            if marker in seen:
                os.write(master, reply)
        except (OSError, ValueError):
            return  # the test ended and closed the terminal

    t = threading.Thread(target=run, daemon=True)
    t.start()
    return t


def forget_what_is_on_screen(master: int) -> None:
    """Read off what the terminal has printed so far, so the next prompt is
    the only one a reader can see."""
    while select.select([master], [], [], 0)[0]:
        os.read(master, 4096)


def confirm_with(monkeypatch, seconds: float) -> bool:
    """Ask the gate's terminal question with a deadline short enough to test."""
    monkeypatch.setattr(gate, "CONFIRM_TIMEOUT_S", seconds)
    cmd = parse_line("press return")
    assert cmd.verb == "press"
    return asyncio.run(terminal_confirm(cmd, Verdict("confirm", reason="sends a message")))


@posix_only
def test_an_answer_typed_after_the_deadline_reaches_the_next_prompt(tty, monkeypatch):
    master = tty()
    assert confirm_with(monkeypatch, 0.2) is False  # nobody answers
    forget_what_is_on_screen(master)
    reader = answer_when_prompted(master, b"[y/N] ", b"y\n")
    assert confirm_with(monkeypatch, 5.0) is True  # the answer typed now is the one read
    reader.join(5)


@posix_only
def test_the_deadline_is_said_out_loud(tty, monkeypatch, capsys):
    tty()
    assert confirm_with(monkeypatch, 0.2) is False
    assert "no answer in" in capsys.readouterr().err


@posix_only
def test_the_prompt_does_not_approve_itself_when_it_expires(tty, monkeypatch, capsys):
    master = tty()
    os.write(master, b"y\n")  # typed before the prompt opens: never its answer
    assert confirm_with(monkeypatch, 0.3) is False
    assert "not run" in capsys.readouterr().err


@posix_only
def test_the_process_exits_after_a_prompt_expires(tty):
    """The abandoned read used to keep the interpreter alive: asyncio.run
    joins the default executor, so a refused confirmation left the CLI sitting
    there instead of exiting."""
    script = """
import asyncio, os, sys
from freefall.commands import parse_line
from freefall.safety import gate
from freefall.safety.gate import Verdict

master, slave = os.openpty()
sys.stdin = os.fdopen(slave, "r")
sys.stdout = os.fdopen(os.dup(slave), "w")
gate.CONFIRM_TIMEOUT_S = 0.2
ran = asyncio.run(gate.terminal_confirm(parse_line("press return"), Verdict("confirm", reason="sends a message")))
print("ran=%s" % ran, file=sys.stderr)
"""
    started = time.monotonic()
    done = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=30)
    assert done.returncode == 0, done.stderr
    assert "ran=False" in done.stderr
    assert time.monotonic() - started < 20


@posix_only
def test_a_pipe_that_never_answers_expires(monkeypatch):
    read_fd, write_fd = os.pipe()
    stream = os.fdopen(read_fd, "r")
    monkeypatch.setattr(sys, "stdin", stream)
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    started = time.monotonic()
    try:
        with pytest.raises(TimeoutError):
            terminal.ask_line("[y/N] ", 0.2)
        assert time.monotonic() - started < 5
    finally:
        stream.close()
        os.close(write_fd)


def windows_pipe(monkeypatch, waiting: list[int]):
    """A Windows pipe as the wait sees it: a handle, and PeekNamedPipe reporting
    how many bytes are waiting (the last answer repeats once the list runs out)."""
    import ctypes as real_ctypes

    def peek(handle, buffer, size, read, available, left):
        available._obj.value = waiting.pop(0) if len(waiting) > 1 else waiting[0]
        return 1

    kernel32 = types.SimpleNamespace(PeekNamedPipe=peek, GetFileType=lambda handle: 3)
    monkeypatch.setitem(sys.modules, "msvcrt", types.SimpleNamespace(get_osfhandle=lambda fd: 1234))
    monkeypatch.setattr(real_ctypes, "windll", types.SimpleNamespace(kernel32=kernel32), raising=False)


def test_the_windows_pipe_wait_reads_the_bytes_that_are_waiting(monkeypatch):
    """The wait polls PeekNamedPipe's byte count, so an empty pipe is not
    reported readable: nothing reads and blocks on it before there are bytes."""
    windows_pipe(monkeypatch, [0, 0, 7])
    started = time.monotonic()
    assert terminal._wait_readable_windows(0, 1.0) is True
    assert time.monotonic() - started < 1.0


def test_the_windows_pipe_wait_gives_up_at_the_deadline(monkeypatch):
    """A pipe that stays empty is not readable, and the wait returns at the
    deadline rather than holding it."""
    windows_pipe(monkeypatch, [0])
    started = time.monotonic()
    assert terminal._wait_readable_windows(0, 0.2) is False
    took = time.monotonic() - started
    assert 0.15 <= took < 2.0, f"waited {took:.2f} s for a 0.2 s deadline"


windows_only = pytest.mark.skipif(sys.platform != "win32", reason="a redirected stdin on Windows needs Windows")


@windows_only
def test_a_redirected_windows_stdin_that_never_writes_expires():
    """The wait asks the pipe how many bytes are waiting, not whether its handle
    is signalled: a pipe the parent keeps open and never writes to must expire
    at the deadline instead of blocking the read behind it. This runs the prompt
    in a child process whose stdin is that pipe, which is what a redirected
    stdin looks like on Windows."""
    script = (
        "import time\n"
        "from freefall.safety import terminal\n"
        "started = time.monotonic()\n"
        "try:\n"
        "    terminal.ask_line('Approve? ', timeout=0.5)\n"
        "except TimeoutError:\n"
        "    print('expired %.2f' % (time.monotonic() - started))\n"
        "else:\n"
        "    print('answered')\n"
    )
    proc = subprocess.Popen(
        [sys.executable, "-c", script],
        stdin=subprocess.PIPE,  # kept open and never written to, so the pipe never answers
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    read = {}

    def collect() -> None:
        read["out"] = proc.stdout.read()
        read["err"] = proc.stderr.read()
        proc.wait()

    reader = threading.Thread(target=collect, daemon=True)
    reader.start()
    reader.join(timeout=20)
    finished = not reader.is_alive()
    if not finished:
        proc.kill()
        reader.join(timeout=5)
    try:
        assert finished, "the prompt never returned: a pipe that never wrote blocked the read"
        # ask_line prints the prompt first, so the line reads "Approve? expired 0.50".
        out = read["out"]
        assert "expired " in out, (out, read["err"])
        took = float(out.split("expired ", 1)[1].split()[0])
        assert took < 5.0, f"the prompt took {took:.2f} s with a 0.5 s deadline"
    finally:
        proc.stdin.close()


@posix_only
def test_a_redirected_windows_stream_that_never_answers_expires(monkeypatch):
    """Windows has no select on a pipe, so the wait goes on the handle itself.

    A prompt with a deadline returns when nothing is coming, and nothing is left
    reading: no thread, no read after the deadline. The simulated stream is what
    a redirected stdin looks like there: not a console, but it has a handle."""
    from freefall.safety import terminal

    class NeverAnswering(io.RawIOBase):
        def fileno(self):
            return 999

        def isatty(self):
            return False

        def readable(self):
            return True

    reads = []
    monkeypatch.setattr(sys, "stdin", NeverAnswering())
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setitem(sys.modules, "msvcrt", types.SimpleNamespace(get_osfhandle=lambda fd: 1234))
    import ctypes as real_ctypes

    kernel32 = types.SimpleNamespace(GetConsoleMode=lambda handle, mode: 0)  # not a console
    monkeypatch.setattr(real_ctypes, "windll", types.SimpleNamespace(kernel32=kernel32), raising=False)
    monkeypatch.setattr(terminal, "_wait_readable_windows", lambda fd, remaining, cancelled=None: False)
    monkeypatch.setattr(terminal.os, "read", lambda fd, size: reads.append(fd) or b"")

    started = time.monotonic()
    with pytest.raises(TimeoutError):
        terminal.ask_line("Approve? ", timeout=0.2)
    took = time.monotonic() - started

    assert took < 1.0, f"returned after {took:.2f} s with a 0.2 s deadline"
    assert reads == [], "nothing was read after the deadline"
    assert terminal._pending == {}, "nothing is left waiting for a reader"


def test_a_pipe_with_an_answer_is_read(monkeypatch):
    read_fd, write_fd = os.pipe()
    os.write(write_fd, b"y\n")
    stream = os.fdopen(read_fd, "r")
    monkeypatch.setattr(sys, "stdin", stream)
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    try:
        assert terminal.ask_line("[y/N] ", 5.0) == "y"
    finally:
        stream.close()
        os.close(write_fd)


class FakeConsole:
    """The Windows console, as msvcrt shows it: `kbhit` and `getwch`. Keys
    arrive only once the prompt is on screen, as a person's would."""

    def __init__(self, keys: str | None, out: io.StringIO):
        self.keys = list(keys) if keys is not None else None  # None: keys never stop
        self.out = out

    def _prompted(self) -> bool:
        return "[y/N]" in self.out.getvalue()

    def kbhit(self) -> bool:
        if not self._prompted():
            return False
        return self.keys is None or bool(self.keys)

    def getwch(self) -> str:
        return "y" if self.keys is None else self.keys.pop(0)


class FakeTty(io.StringIO):
    def isatty(self) -> bool:
        return True

    def fileno(self) -> int:
        return 0  # a console has a descriptor; GetConsoleMode is asked about it


def windows_console(monkeypatch, keys: str | None) -> FakeConsole:
    out = io.StringIO()
    console = FakeConsole(keys, out)
    import ctypes as real_ctypes

    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setitem(
        sys.modules,
        "msvcrt",
        types.SimpleNamespace(kbhit=console.kbhit, getwch=console.getwch, get_osfhandle=lambda fd: 1234),
    )
    kernel32 = types.SimpleNamespace(GetConsoleMode=lambda handle, mode: 1)
    monkeypatch.setattr(real_ctypes, "windll", types.SimpleNamespace(kernel32=kernel32), raising=False)
    monkeypatch.setattr(sys, "stdin", FakeTty())
    monkeypatch.setattr(sys, "stdout", out)
    return console


def test_windows_console_reads_an_answer_and_echoes_it(monkeypatch):
    console = windows_console(monkeypatch, "y\r")
    assert terminal.ask_line("[y/N] ", 5.0) == "y"
    assert console.out.getvalue() == "[y/N] y\n"


def test_windows_console_backspace_takes_a_character_back(monkeypatch):
    console = windows_console(monkeypatch, "y\x08n\r")
    assert terminal.ask_line("[y/N] ", 5.0) == "n"
    assert console.out.getvalue() == "[y/N] y\b \bn\n"


def test_windows_console_skips_an_arrow_key(monkeypatch):
    console = windows_console(monkeypatch, "\xe0H" + "y\r")
    assert terminal.ask_line("[y/N] ", 5.0) == "y"
    assert console.out.getvalue() == "[y/N] y\n"


def test_windows_console_with_no_keys_expires(monkeypatch):
    windows_console(monkeypatch, "")
    started = time.monotonic()
    with pytest.raises(TimeoutError):
        terminal.ask_line("[y/N] ", 0.2)
    assert time.monotonic() - started < 5


def test_windows_console_that_never_stops_typing_expires(monkeypatch):
    windows_console(monkeypatch, None)
    with pytest.raises(TimeoutError):
        terminal.ask_line("[y/N] ", 0.2)


def test_windows_console_ctrl_c_interrupts(monkeypatch):
    windows_console(monkeypatch, "\x03")
    with pytest.raises(KeyboardInterrupt):
        terminal.ask_line("[y/N] ", 5.0)


def windows_handle(monkeypatch, file_type: int, waiting: list[int], reads: list[int], polls: list[int] | None = None):
    """The Windows API surface the wait uses: what kind of handle stdin is, how
    many bytes a pipe has waiting, and what a read returns."""
    import ctypes as real_ctypes

    def peek(handle, buffer, size, read, available, left):
        if polls is not None:
            polls.append(1)
        available._obj.value = waiting.pop(0) if len(waiting) > 1 else waiting[0]
        return 1

    kernel32 = types.SimpleNamespace(
        PeekNamedPipe=peek,
        GetFileType=lambda handle: file_type,
        GetConsoleMode=lambda handle, mode: 0,  # not a console
    )
    monkeypatch.setitem(sys.modules, "msvcrt", types.SimpleNamespace(get_osfhandle=lambda fd: 1234))
    monkeypatch.setattr(real_ctypes, "windll", types.SimpleNamespace(kernel32=kernel32), raising=False)
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setattr(terminal.os, "read", lambda fd, size: reads.append(fd) or b"")


class HandleStdin(io.RawIOBase):
    """A redirected stdin as Windows shows it: no console, but a handle."""

    def fileno(self) -> int:
        return 0

    def isatty(self) -> bool:
        return False

    def readable(self) -> bool:
        return True


class NulStdin(io.RawIOBase):
    """A NUL device as Windows presents it: a character device that reports
    itself as a tty, which is what sent the prompt down the console path."""

    def fileno(self) -> int:
        return 0

    def isatty(self) -> bool:
        return True

    def readable(self) -> bool:
        return True


def test_a_nul_that_reports_a_tty_is_not_read_as_a_console(monkeypatch):
    """Windows reports isatty() for NUL, so the prompt took the console path and
    polled kbhit() until the deadline instead of reading the EOF that was
    already there. GetConsoleMode is what tells a console from another character
    device: it fails on NUL."""
    reads: list[int] = []
    windows_handle(monkeypatch, 2, [0], reads)  # FILE_TYPE_CHAR, not a console
    monkeypatch.setattr(sys, "stdin", NulStdin())
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    monkeypatch.setitem(
        sys.modules, "msvcrt", types.SimpleNamespace(get_osfhandle=lambda fd: 1234, kbhit=lambda: False)
    )

    started = time.monotonic()
    with pytest.raises(EOFError):
        terminal.ask_line("[y/N] ", 5.0)
    took = time.monotonic() - started

    assert took < 1.0, f"polled the console for {took:.2f} s on a NUL device"
    assert reads == [0], "the read behind the wait never answered"


@windows_only
def test_the_real_windows_nul_reads_as_eof_at_once():
    """The same thing against the real device: stdin opened on NUL reports
    isatty() true and answers a read with EOF at once."""
    started = time.monotonic()
    with open("NUL", "r") as nul:
        assert nul.isatty(), "Windows is expected to report NUL as a tty"
        old_stdin, old_stdout = sys.stdin, sys.stdout
        sys.stdin, sys.stdout = nul, io.StringIO()
        try:
            with pytest.raises(EOFError):
                terminal.ask_line("[y/N] ", 5.0)
        finally:
            sys.stdin, sys.stdout = old_stdin, old_stdout
    took = time.monotonic() - started
    assert took < 2.0, f"waited {took:.2f} s on a NUL device with a 5 s deadline"


def test_a_nul_device_is_read_at_once_instead_of_polled(monkeypatch):
    """stdin redirected from NUL is a character device, not a pipe: a read on it
    answers immediately with EOF. Asking PeekNamedPipe about it reported no
    bytes forever, so the prompt sat there for the whole deadline before
    refusing a run nobody could answer."""
    reads: list[int] = []
    windows_handle(monkeypatch, 2, [0], reads)  # FILE_TYPE_CHAR
    monkeypatch.setattr(sys, "stdin", HandleStdin())
    monkeypatch.setattr(sys, "stdout", io.StringIO())

    started = time.monotonic()
    with pytest.raises(EOFError):
        terminal.ask_line("[y/N] ", 5.0)
    took = time.monotonic() - started

    assert took < 1.0, f"waited {took:.2f} s for a deadline it did not need"
    assert reads == [0], "the read behind the wait never answered"


def test_a_nul_device_wait_returns_before_the_deadline(monkeypatch):
    """The wait itself, without a read behind it: a handle that is not a pipe is
    readable now."""
    windows_handle(monkeypatch, 2, [0], [])
    started = time.monotonic()
    assert terminal._wait_readable_windows(0, 1.0) is True
    assert time.monotonic() - started < 0.5


def test_a_withdrawn_prompt_stops_polling(monkeypatch):
    """A prompt whose turn is cancelled must stop waiting: nothing is listening
    for the answer any more, and the poll loop used to hold the process open
    until the deadline ran out."""
    windows_handle(monkeypatch, 3, [0], [])  # FILE_TYPE_PIPE, never any bytes
    monkeypatch.setattr(sys, "stdin", HandleStdin())
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    withdrawn = threading.Event()
    threading.Timer(0.2, withdrawn.set).start()

    started = time.monotonic()
    with pytest.raises(terminal.PromptCancelled):
        terminal.ask_line("[y/N] ", 30.0, withdrawn)
    took = time.monotonic() - started

    assert took < 2.0, f"kept polling {took:.2f} s after the prompt was withdrawn"


def test_a_cancelled_confirm_leaves_nothing_polling(monkeypatch):
    """The gate's confirmation, cancelled while it waits: the thread behind it
    has to stop instead of reading to the deadline and delaying exit."""
    polls: list[int] = []
    windows_handle(monkeypatch, 3, [0], [], polls)
    monkeypatch.setattr(sys, "stdin", HandleStdin())
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    monkeypatch.setattr(gate, "CONFIRM_TIMEOUT_S", 5.0)
    cmd = parse_line("press return")

    async def cancel_mid_prompt() -> None:
        task = asyncio.create_task(terminal_confirm(cmd, Verdict("confirm", reason="sends a message")))
        await asyncio.sleep(0.2)
        task.cancel()
        try:
            await task
        except asyncio.CancelledError:
            pass

    started = time.monotonic()
    asyncio.run(cancel_mid_prompt())
    assert time.monotonic() - started < 2.0, "the cancelled prompt held the run open"

    settled = len(polls)
    time.sleep(0.3)
    assert len(polls) <= settled + 1, "the prompt kept polling after the turn was cancelled"


def test_an_in_memory_stream_keeps_the_deadline(monkeypatch):
    """A stdin with no file descriptor cannot be polled, so the read runs in a
    worker thread: the deadline still has to hold, as it did before the prompt
    owned it."""
    monkeypatch.setattr(sys, "stdin", io.StringIO())
    monkeypatch.setattr(sys, "stdout", io.StringIO())
    blocked = threading.Event()

    def never_answers(prompt: str) -> str:
        blocked.wait(10)
        return "y"

    monkeypatch.setattr("builtins.input", never_answers)
    started = time.monotonic()
    try:
        with pytest.raises(TimeoutError):
            terminal.ask_line("[y/N] ", 0.2)
        took = time.monotonic() - started
        assert took < 2.0, f"waited {took:.2f} s with a 0.2 s deadline"
    finally:
        blocked.set()
