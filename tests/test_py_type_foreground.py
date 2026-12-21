"""A long live `type` on Windows stops when another window takes the
foreground between chunks (Executor.foreground, act/win_focus.py).

Offline: the real Executor and WindowsBackend.post run against a fake
SendInput and a fake foreground. Nothing reads the desktop or sends input.
"""

from __future__ import annotations

import ast
import asyncio
import inspect
from types import SimpleNamespace

import pytest

from freefall import cli
from freefall.act import win_focus
from freefall.act import windows as W
from freefall.act.executor import FOREGROUND_CHANGED, Executor
from freefall.act.interrupt import ESC_KEYCODE, UserInputMonitor
from freefall.clock import SessionClock
from freefall.commands import parse_line
from freefall.safety.killswitch import KillSwitch

EDITOR, OTHER_APP, OWN_DIALOG = 0x1001, 0x2002, 0x1003
TEXT = "".join(chr(ord("a") + i // 20) for i in range(100))  # five chunks: a*20 b*20 c*20 d*20 e*20


class Desktop:
    """A fake foreground plus a fake SendInput that routes each typed
    character to whichever window is in front when it arrives."""

    def __init__(self, switch_at: int | None = None, to: int = OTHER_APP):
        self.front = EDITOR
        self.typed: dict[int, str] = {}
        self.keys: list[tuple[int, int, bool]] = []  # (window, vk, up)
        self.reads = 0
        self.switch_at, self.to = switch_at, to
        self.chars = 0

    def foreground(self) -> int:
        self.reads += 1
        return self.front

    def SendInput(self, n, array, size):  # noqa: N802 - user32 name
        for inp in array[:n]:
            ki = inp.ki
            if ki.dwFlags & W.KEYEVENTF_UNICODE:
                if not ki.dwFlags & W.KEYEVENTF_KEYUP:
                    self.typed[self.front] = self.typed.get(self.front, "") + chr(ki.wScan)
                    self.chars += 1
                    if self.chars == self.switch_at:
                        self.front = self.to  # the window changes on its own
            else:
                self.keys.append((self.front, ki.wVk, bool(ki.dwFlags & W.KEYEVENTF_KEYUP)))
        return n

    def MapVirtualKeyW(self, vk, mode):  # noqa: N802 - user32 name
        return 0x2A


@pytest.fixture
def desk(monkeypatch):
    monkeypatch.setattr(W, "time", SimpleNamespace(sleep=lambda _s: None))

    def make(switch_at=None, to=OTHER_APP, killswitch=None, watched=True):
        d = Desktop(switch_at, to)
        backend = W.WindowsBackend.__new__(W.WindowsBackend)
        backend._user32 = d  # the real _dispatch calls this fake SendInput
        ex = Executor(backend, SessionClock(), killswitch, live=True)
        if watched:
            ex.foreground = d.foreground
        return d, ex

    return make


def run(ex, *lines):
    async def go():
        res = None
        for line in lines:
            res = await ex.execute(parse_line(line), None)
        return res

    return asyncio.run(go())


@pytest.mark.parametrize("to", [OTHER_APP, OWN_DIALOG], ids=["another app", "a dialog of the same app"])
def test_foreground_change_after_chunk_two_stops_the_rest(desk, to):
    # Main sends the remaining 60 characters into the new window.
    d, ex = desk(switch_at=40, to=to)
    res = run(ex, "hold shift", f'type "{TEXT}"')
    assert res.error == FOREGROUND_CHANGED and not res.injected
    assert d.typed == {EDITOR: "a" * 20 + "b" * 20}
    assert d.typed.get(to, "") == ""
    assert [e.text for e in res.events] == ["a" * 20, "b" * 20]  # the unsent tail is dropped
    # release_all let go of the held Shift.
    shift = W.VK_NAMES["shift"]
    assert d.keys[0] == (EDITOR, shift, False) and d.keys[-1][1:] == (shift, True)
    assert not ex.held.keys
    assert d.reads == 3  # baseline before chunk 1, then before chunks 2 and 3


def test_steady_foreground_types_every_chunk(desk):
    d, ex = desk()
    res = run(ex, f'type "{TEXT}"')
    assert res.error is None and res.injected
    assert d.typed == {EDITOR: TEXT}
    assert d.reads == 5


def test_limit_a_change_during_one_chunk_still_delivers_that_chunk(desk):
    # The check runs between chunks: a change after 50 characters lets the
    # other 10 of chunk 3 through, then nothing more.
    d, ex = desk(switch_at=50)
    res = run(ex, f'type "{TEXT}"')
    assert res.error == FOREGROUND_CHANGED
    assert d.typed == {EDITOR: "a" * 20 + "b" * 20 + "c" * 10, OTHER_APP: "c" * 10}


def test_without_a_foreground_reader_typing_is_unchanged(desk):
    # Off Windows the CLI sets no reader: the change goes unnoticed, as on main.
    d, ex = desk(switch_at=40, watched=False)
    res = run(ex, f'type "{TEXT}"')
    assert res.error is None
    assert d.typed == {EDITOR: TEXT[:40], OTHER_APP: TEXT[40:]}


def test_baseline_is_read_at_the_first_chunk_only_for_live_type(desk):
    d, ex = desk()
    run(ex, "hold shift", "press a", "release shift")
    assert d.reads == 0
    # A change before the line starts is the window the line types into.
    d.front = OTHER_APP
    res = run(ex, 'type "short"')
    assert res.error is None and d.typed == {OTHER_APP: "short"} and d.reads == 1


def test_dry_run_never_reads_the_foreground():
    reads = []
    ex = Executor(SimpleNamespace(post=lambda _e: None), SessionClock(), live=False)
    ex.foreground = lambda: reads.append(1) or EDITOR
    res = asyncio.run(ex.execute(parse_line(f'type "{TEXT}"'), None))
    assert res.error is None and reads == []


def test_user_takeover_still_stops_as_before(desk):
    d, ex = desk()
    takeovers = [0]
    ex.user_event_count = lambda: takeovers[0]
    real = d.SendInput

    def send(n, array, size):
        sent = real(n, array, size)
        if d.chars == 40:
            takeovers[0] += 1
        return sent

    d.SendInput = send
    res = run(ex, f'type "{TEXT}"')
    assert res.error == "typing interrupted by user input"
    assert d.typed == {EDITOR: TEXT[:40]}


def test_esc_twice_still_stops_as_before(desk):
    ks = KillSwitch()
    monitor = UserInputMonitor(ks)
    d, ex = desk(killswitch=ks)
    ex.user_event_count = lambda: monitor.user_events
    real = d.SendInput

    def send(n, array, size):
        sent = real(n, array, size)
        if d.chars == 20:
            monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=10.0)
            monitor.handle("key_down", ESC_KEYCODE, tagged=False, now=10.2)
        return sent

    d.SendInput = send
    res = run(ex, f'type "{TEXT}"')
    assert ks.reason == "Esc pressed twice"
    assert res.error == "stopped by kill switch"
    assert d.typed == {EDITOR: TEXT[:20]}


# ------------------------------------------------------------- the reader
def test_foreground_hwnd_returns_the_handle(monkeypatch):
    monkeypatch.setattr(win_focus, "_user32", SimpleNamespace(GetForegroundWindow=lambda: 0x00ABCDEF))
    assert win_focus.foreground_hwnd() == 0x00ABCDEF


@pytest.mark.parametrize("answer", [None, 0])
def test_foreground_hwnd_without_a_window_is_zero(monkeypatch, answer):
    monkeypatch.setattr(win_focus, "_user32", SimpleNamespace(GetForegroundWindow=lambda: answer))
    assert win_focus.foreground_hwnd() == 0


def test_foreground_hwnd_failure_is_zero(monkeypatch):
    def boom():
        raise OSError("no desktop")

    monkeypatch.setattr(win_focus, "_user32", SimpleNamespace(GetForegroundWindow=boom))
    assert win_focus.foreground_hwnd() == 0


# ------------------------------------------------------------- CLI wiring
def test_watch_foreground_sets_the_reader_on_windows_only():
    for platform, expected in [("win32", win_focus.foreground_hwnd), ("darwin", None), ("linux", None)]:
        ex = Executor(SimpleNamespace(post=lambda _e: None), SessionClock(), live=True)
        cli.watch_foreground(ex, platform)
        assert ex.foreground is expected, platform


def test_run_wires_the_reader_right_after_the_executor():
    body = ast.parse(inspect.getsource(cli._run_async)).body[0].body
    names = []
    for stmt in body:
        if isinstance(stmt, ast.Assign) and isinstance(stmt.value, ast.Call):
            names.append(getattr(stmt.value.func, "id", None))
        elif isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call):
            call = stmt.value
            names.append((getattr(call.func, "id", None), [ast.unparse(a) for a in call.args]))
    at = names.index("Executor")
    assert names[at + 1] == ("watch_foreground", ["executor"])
