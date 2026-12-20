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
    monkeypatch.setattr(terminal, "_wait_readable_windows", lambda fd, remaining: False)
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


def windows_console(monkeypatch, keys: str | None) -> FakeConsole:
    out = io.StringIO()
    console = FakeConsole(keys, out)
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setitem(sys.modules, "msvcrt", types.SimpleNamespace(kbhit=console.kbhit, getwch=console.getwch))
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
