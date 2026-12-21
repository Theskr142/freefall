"""The Windows CLI names the focused classic text control for the gate (#1260).

Without a focus source every spaced `type` asked "the focused element is
unknown". On Windows the CLI now reads the focused window of the app in front
and names it only when it is a plain classic Edit or RichEdit control. user32
is a fake here: the desktop is never read and nothing is typed or clicked.
"""

import ast
import asyncio
import inspect
import sys
import time

import pytest

from freefall import cli
from freefall.act import win_keyboard_focus
from freefall.act.win_keyboard_focus import (
    ES_MULTILINE,
    ES_PASSWORD,
    FOCUS_MOVED,
    FOCUS_REPORT_LAG_S,
    GUI_INMENUMODE,
    GUI_INMOVESIZE,
    GUI_POPUPMENUMODE,
    GUI_SYSTEMMENUMODE,
    focused_brain,
    focused_text_control,
    keyboard_target,
    keys_reach,
)
from freefall.brain.loop import Brain
from freefall.commands import parse_line
from freefall.decide.fake import FakeDecider
from freefall.safety.gate import SafetyGate
from freefall.server import dispatch

from brain_host import as_brain_host
from test_brain import make

ME, NOTEPAD, OTHER, TERMINAL = 10, 20, 30, 40
UNKNOWN = "the focused element is unknown"


class FakeUser32:
    """Windows by handle: (thread, pid, root, class, caption, style, password char)."""

    def __init__(self, front=1, focus=2, console=0):
        self.front, self.console_hwnd = front, console
        self.windows = {
            1: (5, NOTEPAD, 1, "Notepad", "Untitled - Notepad", 0, 0),
            2: (5, NOTEPAD, 1, "Edit", "secret typed text", ES_MULTILINE, 0),
        }
        self.focused = {5: focus}
        self.captions_read: list[int] = []

    def add(self, hwnd, thread, pid, root, cls, caption="", style=0, pw=0):
        self.windows[hwnd] = (thread, pid, root, cls, caption, style, pw)

    def foreground(self):
        return self.front

    def thread_pid(self, hwnd):
        w = self.windows.get(hwnd)
        return (w[0], w[1]) if w else (0, 0)

    def focus_of(self, thread):
        return self.focused.get(thread, 0)

    def root(self, hwnd):
        return self.windows[hwnd][2]

    def class_name(self, hwnd):
        return self.windows[hwnd][3]

    def caption(self, hwnd):
        self.captions_read.append(hwnd)
        return self.windows[hwnd][4]

    def style(self, hwnd):
        return self.windows[hwnd][5]

    def password_char(self, hwnd):
        return self.windows[hwnd][6]

    def console(self):
        return self.console_hwnd


def focus(api):
    return focused_text_control(api, own_pid=ME)


def test_a_classic_edit_is_named_by_its_window_never_by_its_text():
    api = FakeUser32()
    assert focus(api) == {"role": "document", "title": "Untitled - Notepad"}
    assert api.captions_read == [1], "the edit's own text is never read"
    single = FakeUser32()
    single.windows[2] = (5, NOTEPAD, 1, "RichEdit20W", "", 0, 0)
    assert focus(single) == {"role": "field", "title": "Untitled - Notepad"}
    for cls in ("EDIT", "RichEditD2DPT", "RICHEDIT50W"):
        api.windows[2] = (5, NOTEPAD, 1, cls, "", ES_MULTILINE, 0)
        assert focus(api)["role"] == "document", cls


def test_a_dialog_names_its_caption_as_the_dialog():
    api = FakeUser32()
    api.windows[1] = (5, NOTEPAD, 1, "#32770", "Delete Report 12?", 0, 0)
    api.windows[2] = (5, NOTEPAD, 1, "Edit", "", 0, 0)
    assert focus(api) == {"role": "field", "title": "Delete Report 12?", "dialog": "Delete Report 12?"}


@pytest.mark.parametrize(
    "why, change",
    [
        ("a button", lambda a: a.add(2, 5, NOTEPAD, 1, "Button")),
        ("a browser page", lambda a: a.add(2, 5, NOTEPAD, 1, "Chrome_RenderWidgetHostHWND")),
        ("a XAML text box", lambda a: a.add(2, 5, NOTEPAD, 1, "Windows.UI.Input.InputSite.WindowClass")),
        ("a password style", lambda a: a.add(2, 5, NOTEPAD, 1, "Edit", style=ES_PASSWORD)),
        ("a password character", lambda a: a.add(2, 5, NOTEPAD, 1, "Edit", pw=ord("*"))),
        ("an edit that did not answer", lambda a: a.add(2, 5, NOTEPAD, 1, "Edit", pw=None)),
        ("focus in another app", lambda a: a.add(2, 5, OTHER, 1, "Edit")),
        ("focus under another window", lambda a: (a.add(3, 5, NOTEPAD, 3, "Notepad"), a.add(2, 5, NOTEPAD, 3, "Edit"))),
        ("no focus", lambda a: a.focused.update({5: 0})),
        ("no window in front", lambda a: setattr(a, "front", 0)),
        ("this process in front", lambda a: (a.add(1, 5, ME, 1, "Notepad"), a.add(2, 5, ME, 1, "Edit"))),
        ("the console in front", lambda a: setattr(a, "console_hwnd", 1)),
        (
            "a terminal in front",
            lambda a: (
                a.add(1, 5, TERMINAL, 1, "CASCADIA_HOSTING_WINDOW_CLASS", "PowerShell"),
                a.add(2, 5, TERMINAL, 1, "Windows.UI.Input.InputSite.WindowClass"),
            ),
        ),
    ],
)
def test_anything_else_is_not_named(why, change):
    api = FakeUser32()
    change(api)
    assert focus(api) is None, why


def test_a_failing_call_reads_as_unknown(monkeypatch):
    class Broken(FakeUser32):
        def class_name(self, hwnd):
            raise OSError("gone")

    monkeypatch.setattr(win_keyboard_focus, "_api", Broken())
    assert win_keyboard_focus.read_focus() is None


GUI_CARETBLINKING = 0x0001
MENUS = [
    ("the menu bar after Alt", GUI_INMENUMODE),
    ("a context menu", GUI_INMENUMODE | GUI_POPUPMENUMODE),
    ("the system menu", GUI_INMENUMODE | GUI_SYSTEMMENUMODE),
    ("a window being moved or sized", GUI_INMOVESIZE),
]


def test_keys_reach_the_focused_window_only_with_no_menu_open():
    assert keyboard_target(0, 2, 0) == 2
    assert keyboard_target(GUI_CARETBLINKING, 2, 0) == 2
    for why, flags in MENUS:
        assert keyboard_target(flags, 2, 0) == 0, why
        assert keyboard_target(flags, 2, 1) == 0, why
    assert keyboard_target(0, 2, 1) == 0, "a menu owner without a mode flag"


class FakeDlls:
    """user32 and kernel32 functions for the real User32 wrapper: a Notepad
    window with its multi-line Edit focused. Nothing on the desktop is read."""

    def __init__(self, flags=0, menu_owner=0):
        self.flags, self.menu_owner = flags, menu_owner

    def GetForegroundWindow(self):  # noqa: N802 - Win32 names
        return 1

    def GetWindowThreadProcessId(self, hwnd, pid):  # noqa: N802
        pid._obj.value = NOTEPAD
        return 5

    def GetGUIThreadInfo(self, thread, info):  # noqa: N802
        i = info._obj
        i.flags, i.hwndActive, i.hwndFocus, i.hwndMenuOwner = self.flags, 1, 2, self.menu_owner or None
        return thread == 5

    def GetAncestor(self, hwnd, how):  # noqa: N802
        return 1

    def GetClassNameW(self, hwnd, buf, n):  # noqa: N802
        buf.value = "Notepad" if hwnd == 1 else "Edit"
        return len(buf.value)

    def GetWindowTextW(self, hwnd, buf, n):  # noqa: N802
        buf.value = "Untitled - Notepad"
        return len(buf.value)

    def GetWindowLongW(self, hwnd, index):  # noqa: N802
        return ES_MULTILINE

    def SendMessageTimeoutW(self, hwnd, msg, wp, lp, flags, timeout, out):  # noqa: N802
        out._obj.value = 0
        return 1

    def GetConsoleWindow(self):  # noqa: N802
        return 0


def wrapper(dlls):
    api = win_keyboard_focus.User32()  # loads the DLLs and declares; calls nothing
    api._u = api._k = dlls
    return api


@pytest.mark.skipif(sys.platform != "win32", reason="the ctypes wrapper loads user32")
def test_the_wrapper_names_the_edit_only_with_no_menu_open(monkeypatch):
    api = wrapper(FakeDlls())
    assert focused_text_control(api, own_pid=ME) == {"role": "document", "title": "Untitled - Notepad"}
    assert verdict(windows_brain(monkeypatch, api), 'type "fix the typo"')[0].action == "allow"
    for why, flags in MENUS:
        api = wrapper(FakeDlls(flags=flags, menu_owner=1))
        assert focused_text_control(api, own_pid=ME) is None, why
        v, targets = verdict(windows_brain(monkeypatch, api), 'type "fix the typo"')
        assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN), why


def test_the_lag_matches_the_server():
    assert FOCUS_REPORT_LAG_S == dispatch.FOCUS_REPORT_LAG_S


def test_only_windows_gets_the_reader():
    assert focused_brain(Brain, platform="darwin") is Brain
    assert focused_brain(Brain, platform="linux") is Brain
    assert focused_brain(Brain, platform="win32") is not Brain
    assert issubclass(focused_brain(Brain, platform="win32"), Brain)


def test_the_cli_builds_its_brain_with_the_reader():
    tree = ast.parse(inspect.getsource(cli))
    calls = [
        n.value
        for n in ast.walk(tree)
        if isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "brain" for t in n.targets)
    ]
    built = [c.func for c in calls if isinstance(c, ast.Call)]
    assert any(
        isinstance(f, ast.Call)
        and getattr(f.func, "id", None) == "focused_brain"
        and [getattr(a, "id", None) for a in f.args] == ["Brain"]
        for f in built
    ), "brain = focused_brain(Brain)(...)"


def windows_brain(monkeypatch, api, reader=True):
    as_brain_host(monkeypatch, "windows")
    brain, *_ = make(['done "x"\n'], platform="windows")
    if reader:
        brain.__class__ = focused_brain(Brain, platform="win32")
    monkeypatch.setattr(win_keyboard_focus, "_api", api)
    return brain


def verdict(brain, line):
    cmd = parse_line(line)
    plan = brain._plan(cmd)
    return asyncio.run(brain.gate.assess(cmd, targets=plan["targets"], held=plan["held"])), plan["targets"]


def test_spaced_typing_into_a_classic_edit_runs(monkeypatch):
    v, targets = verdict(windows_brain(monkeypatch, FakeUser32()), 'type "hello from Freefall"')
    assert targets == [{"role": "document", "title": "Untitled - Notepad"}]
    assert (v.action, v.reason) == ("allow", "")


def test_without_the_reader_it_asks_as_before(monkeypatch):
    v, targets = verdict(windows_brain(monkeypatch, FakeUser32(), reader=False), 'type "hello from Freefall"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)


@pytest.mark.parametrize("platform", ["macos", "linux"])
def test_macos_and_linux_still_ask(monkeypatch, platform):
    as_brain_host(monkeypatch, platform)
    brain, *_ = make(['done "x"\n'], platform=platform)
    brain.__class__ = focused_brain(Brain, platform={"macos": "darwin", "linux": "linux"}[platform])
    monkeypatch.setattr(win_keyboard_focus, "_api", FakeUser32())
    v, targets = verdict(brain, 'type "hello from Freefall"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)


def test_return_in_the_edit_still_asks(monkeypatch):
    brain = windows_brain(monkeypatch, FakeUser32())
    v, targets = verdict(brain, "press enter")
    assert targets and v.action == "confirm"
    assert v.reason == 'the focused element is document "Untitled - Notepad", where Return may send'
    # A typed line break asks by its own rule, whatever has focus.
    brain._client_stale = False
    v, _ = verdict(brain, r'type "hello\n"')
    assert v.action == "confirm"


def titled(caption, style=0):
    api = FakeUser32()
    api.windows[1] = (5, NOTEPAD, 1, "Notepad", caption, 0, 0)
    api.windows[2] = (5, NOTEPAD, 1, "Edit", "", style, 0)
    return api


@pytest.mark.parametrize(
    "caption",
    ["Address and search bar", "Search or enter address", "ADDRESS AND SEARCH BAR", "Address  and   search bar"],
)
def test_return_still_asks_in_a_window_titled_like_an_address_bar(monkeypatch, caption):
    # The title is the window's caption, not the edit's. It must not pass for
    # a browser address bar, whose Return the gate lets through.
    api = titled(caption)
    assert focus(api) is None
    v, targets = verdict(windows_brain(monkeypatch, api), "press enter")
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)


@pytest.mark.parametrize(
    "caption, style, role",
    [("Address and search bar - Notepad", 0, "field"), ("Address and search bar", ES_MULTILINE, "document")],
)
def test_other_captions_with_those_words_are_still_named_and_return_asks(monkeypatch, caption, style, role):
    api = titled(caption, style)
    assert focus(api) == {"role": role, "title": caption}
    v, _ = verdict(windows_brain(monkeypatch, api), "press enter")
    assert (v.action, v.reason) == ("confirm", f'the focused element is {role} "{caption}", where Return may send')


@pytest.mark.parametrize(
    "why, change",
    [
        ("a button", lambda a: a.add(2, 5, NOTEPAD, 1, "Button", "OK")),
        ("a password edit", lambda a: a.add(2, 5, NOTEPAD, 1, "Edit", style=ES_PASSWORD)),
        ("another app", lambda a: a.add(2, 5, OTHER, 1, "Edit")),
        (
            "the terminal",
            lambda a: (
                a.add(1, 5, TERMINAL, 1, "ConsoleWindowClass", "Command Prompt"),
                a.add(2, 5, TERMINAL, 1, "ConsoleWindowClass", "Command Prompt"),
            ),
        ),
    ],
)
def test_other_focus_still_asks(monkeypatch, why, change):
    api = FakeUser32()
    change(api)
    v, targets = verdict(windows_brain(monkeypatch, api), 'type "hello from Freefall"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN), why


def test_stale_focus_still_asks(monkeypatch):
    # A line that may have moved focus ran just now: too soon to read it.
    brain = windows_brain(monkeypatch, FakeUser32())
    brain._note_focus_moved()
    v, targets = verdict(brain, 'type "hello from Freefall"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)
    brain._focus_moved_t = time.monotonic() - FOCUS_REPORT_LAG_S - 0.1
    brain._client_stale = False  # the next turn: lines planned before have run
    assert verdict(brain, 'type "hello from Freefall"')[0].action == "allow"
    # A click planned earlier in this turn may move focus before the type runs.
    brain = windows_brain(monkeypatch, FakeUser32())
    verdict(brain, "click 10 10")
    v, targets = verdict(brain, 'type "hello from Freefall"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)


def test_no_focus_is_read_while_a_confirmation_is_open(monkeypatch):
    brain = windows_brain(monkeypatch, FakeUser32())
    brain._answering = True
    assert brain.client_focus() is None


def test_unchanged_gate_floor_without_focus(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    v = asyncio.run(SafetyGate(None, platform="windows").assess(parse_line('type "hello from Freefall"')))
    assert (v.action, v.reason) == ("confirm", UNKNOWN)


# The gate checks a line before it is sent; the risk check can take a second.
# A line checked against a named edit is sent only while the same window is
# in front and its keys still reach the same window.

CHAT, CHAT_EDIT, FIND_EDIT = 3, 4, 6
TYPED = "hello from Freefall"


def with_chat(api=None):
    """Notepad in front with its Edit focused, and a chat window behind it."""
    api = api or FakeUser32()
    api.add(CHAT, 7, OTHER, CHAT, "ChatWindow", "Team chat")
    api.add(CHAT_EDIT, 7, OTHER, CHAT, "Edit", "")
    api.focused[7] = CHAT_EDIT
    api.add(FIND_EDIT, 5, NOTEPAD, 1, "Edit", "")
    return api


def chat_comes_forward(api):
    api.front = CHAT


MOVES = [
    ("another app comes forward", chat_comes_forward),
    ("focus moves to another edit of the same window", lambda a: a.focused.update({5: FIND_EDIT})),
    ("a menu opens", lambda a: a.focused.update({5: 0})),
    ("the console comes forward", lambda a: (setattr(a, "front", 9), a.add(9, 8, TERMINAL, 9, "ConsoleWindowClass"))),
]


class SlowCheck(FakeDecider):
    """A risk check during which `during(api)` happens to the desktop."""

    def __init__(self, api, during=None):
        super().__init__({"risk": 0, "step_done": 0.9})
        self.api, self.during = api, during

    async def decide(self, questions, **kw):
        if self.during and any(q.name == "risk" for q in questions):
            self.during(self.api)
        return await super().decide(questions, **kw)


def run_lines(monkeypatch, api, script, during=None, **cfg):
    as_brain_host(monkeypatch, "windows")
    brain, _, backend, _ = make(script, decider=SlowCheck(api, during), platform="windows", **cfg)
    brain.__class__ = focused_brain(Brain, platform="win32")
    printed = []
    brain.print = printed.append
    monkeypatch.setattr(win_keyboard_focus, "_api", api)
    result = asyncio.run(brain.run("write a note"))
    typed = "".join(e.text for e in backend.posted if e.kind == "unicode")
    return brain, result, backend, typed, printed


def test_focus_that_stays_put_types_the_whole_line(monkeypatch):
    brain, result, _, typed, _ = run_lines(monkeypatch, with_chat(), f'type "{TYPED}"\ndone "ok"\n')
    assert (typed, result.status) == (TYPED, "done")
    assert brain._keys_seen() == {}


@pytest.mark.parametrize("why, move", MOVES)
def test_focus_that_moves_during_the_check_gets_nothing(monkeypatch, why, move):
    brain, result, backend, typed, printed = run_lines(
        monkeypatch, with_chat(), f'type "{TYPED}"\ndone "ok"\n', during=move
    )
    assert typed == "", why
    assert not backend.posted, why
    assert f"  REFUSED type line: {FOCUS_MOVED}" in printed, why
    assert brain.killswitch.stopped and result.status != "done", why
    assert any(FOCUS_MOVED in f for f in brain.feedback), why
    assert brain._keys_seen() == {}


def test_a_space_checked_against_the_edit_is_not_pressed_elsewhere(monkeypatch):
    brain, _, backend, _, printed = run_lines(monkeypatch, with_chat(), "press space\n", during=chat_comes_forward)
    assert not backend.posted
    assert f"  REFUSED press line: {FOCUS_MOVED}" in printed


def test_a_yes_in_the_console_does_not_send_the_line_to_the_console(monkeypatch):
    # Return in the edit asks. The user answers in the console, which is in
    # front when the line would be sent: the Return is refused, not pressed
    # in the console.
    api = with_chat()
    api.add(9, 8, TERMINAL, 9, "ConsoleWindowClass")

    async def yes_in_the_console(cmd, verdict):
        api.front = 9
        return True

    as_brain_host(monkeypatch, "windows")
    brain, _, backend, _ = make(["press enter\n", 'done "ok"\n'], platform="windows", dry_run=False)
    brain.__class__ = focused_brain(Brain, platform="win32")
    brain.gate.live, brain.gate.confirm = True, yes_in_the_console
    printed = []
    brain.print = printed.append
    monkeypatch.setattr(win_keyboard_focus, "_api", api)
    asyncio.run(brain.run("press enter"))
    assert not backend.posted
    assert f"  REFUSED press line: {FOCUS_MOVED}" in printed
    # The user answers and focus comes back to the edit: Return is pressed.
    api = with_chat()

    async def yes(cmd, verdict):
        return True

    brain, _, backend, _ = make(["press enter\n", 'done "ok"\n'], platform="windows", dry_run=False)
    brain.__class__ = focused_brain(Brain, platform="win32")
    brain.gate.live, brain.gate.confirm = True, yes
    monkeypatch.setattr(win_keyboard_focus, "_api", api)
    asyncio.run(brain.run("press enter"))
    assert [e.kind for e in backend.posted] == ["key_down", "key_up"]


def test_lines_that_did_not_name_an_edit_are_not_held_to_it(monkeypatch):
    # A click never reads focus: it runs whatever comes forward.
    _, _, backend, _, printed = run_lines(
        monkeypatch, with_chat(), 'click 10 10\ndone "ok"\n', during=chat_comes_forward
    )
    assert "mouse_down" in [e.kind for e in backend.posted]
    assert not any(FOCUS_MOVED in p for p in printed)
    # Typing without a space or line break needs no focus: it runs too.
    _, _, _, typed, printed = run_lines(
        monkeypatch, with_chat(), 'type "hello"\ndone "ok"\n', during=chat_comes_forward
    )
    assert typed == "hello"
    assert not any(FOCUS_MOVED in p for p in printed)


def test_only_the_line_that_named_the_edit_is_held_to_it(monkeypatch):
    # Streamed lines are planned before earlier ones run. A typed line may
    # move focus, so the line planned after it names nothing: the gate asks
    # for that one, and it is not held to the edit.
    api = with_chat()
    brain = windows_brain(monkeypatch, api)
    first, second = parse_line('type "one two"'), parse_line('type "three four"')
    brain._plan(first)
    brain._plan(second)
    assert list(brain._keys_seen()) == [id(first)]
    chat_comes_forward(api)
    assert asyncio.run(brain._still_in_front(second)) is None
    assert asyncio.run(brain._still_in_front(first)) == FOCUS_MOVED
    assert brain._keys_seen() == {}
    # A line dropped before it is sent leaves nothing behind.
    api.front, brain._client_stale = 1, False  # the next turn
    third = parse_line('type "five six"')
    brain._plan(third)
    assert list(brain._keys_seen()) == [id(third)]
    brain._not_run(third)
    assert brain._keys_seen() == {}
    # Unknown focus records nothing.
    api.focused[5], brain._client_stale = 0, False
    fourth = parse_line('type "seven eight"')
    brain._plan(fourth)
    assert brain._keys_seen() == {}
    assert asyncio.run(brain._still_in_front(fourth)) is None


def test_a_send_time_read_that_fails_refuses_the_line(monkeypatch):
    api = with_chat()
    brain = windows_brain(monkeypatch, api)
    line = parse_line(f'type "{TYPED}"')
    brain._plan(line)

    class Gone(FakeUser32):
        def foreground(self):
            raise OSError("gone")

    monkeypatch.setattr(win_keyboard_focus, "_api", Gone())
    assert asyncio.run(brain._still_in_front(line)) == FOCUS_MOVED


def test_keys_reach_the_front_window_and_its_focus():
    api = with_chat()
    assert keys_reach(api) == (1, 2)
    api.focused[5] = 0
    assert keys_reach(api) == (1, 0), "a menu open"
    api.front = 0
    assert keys_reach(api) == (0, 0)
    chat_comes_forward(api)
    assert keys_reach(api) == (CHAT, CHAT_EDIT)


def test_focus_that_moves_while_it_is_read_is_not_named(monkeypatch):
    class Moving(FakeUser32):
        def style(self, hwnd):
            self.front = CHAT  # the chat comes forward mid-read
            return super().style(hwnd)

    for read in (win_keyboard_focus.read_focus_at, win_keyboard_focus.read_focus):
        monkeypatch.setattr(win_keyboard_focus, "_api", with_chat(Moving()))
        assert read() is None, read.__name__
    monkeypatch.setattr(win_keyboard_focus, "_api", with_chat())
    assert win_keyboard_focus.read_focus_at() == ({"role": "document", "title": "Untitled - Notepad"}, (1, 2))


def test_a_transient_edit_cannot_name_the_button_that_regains_focus(monkeypatch):
    class BriefEdit(FakeUser32):
        def focus_of(self, thread):
            # Focus visits the edit only while its class and style are read.
            return 2 if self.reading_edit else 8

        def console(self):
            self.reading_edit = True
            return 0

        def style(self, hwnd):
            self.reading_edit = False
            return super().style(hwnd)

    api = BriefEdit()
    api.reading_edit = False
    api.add(8, 5, NOTEPAD, 1, "Button", "Send")
    v, targets = verdict(windows_brain(monkeypatch, api), f'type "{TYPED}"')
    assert (targets, v.action, v.reason) == ([], "confirm", UNKNOWN)


def test_foreground_changes_while_reading_the_old_threads_focus(monkeypatch):
    class LateSwitch(FakeUser32):
        switching = False

        def focus_of(self, thread):
            if self.switching:
                self.front = CHAT
            return super().focus_of(thread)

    api = with_chat(LateSwitch())
    brain = windows_brain(monkeypatch, api)
    line = parse_line(f'type "{TYPED}"')
    brain._plan(line)
    api.switching = True
    assert asyncio.run(brain._still_in_front(line)) == FOCUS_MOVED


def test_a_deliberate_click_then_typing_does_not_bind_to_the_old_edit(monkeypatch):
    api = with_chat()
    brain = windows_brain(monkeypatch, api)
    brain._plan(parse_line("click 10 10"))
    line = parse_line(f'type "{TYPED}"')
    assert brain._plan(line)["targets"] == []
    chat_comes_forward(api)
    assert asyncio.run(brain._still_in_front(line)) is None


@pytest.mark.parametrize("change", [{"pw": 42}, {"style": ES_PASSWORD}, {"pw": None}])
def test_same_edit_no_longer_safe_at_send_time(monkeypatch, change):
    def protect(api):
        api.add(2, 5, NOTEPAD, 1, "Edit", **change)

    brain, result, backend, _, printed = run_lines(
        monkeypatch, with_chat(), f'type "{TYPED}"\ndone "ok"\n', during=protect
    )
    assert not backend.posted
    assert result.status == "stopped" and brain._keys_seen() == {}
    assert f"  REFUSED type line: {FOCUS_MOVED}" in printed


@pytest.mark.parametrize("hwnd", [1, 2])
def test_a_top_level_edit_is_never_asked_for_its_text(hwnd):
    api = FakeUser32(focus=hwnd)
    api.add(1, 5, NOTEPAD, 1, "Edit", "synthetic value")
    assert focus(api) is None
    assert api.captions_read == []


def test_focus_restored_before_send_still_types(monkeypatch):
    def restore(api):
        chat_comes_forward(api)
        api.front = 1

    _, result, _, typed, _ = run_lines(monkeypatch, with_chat(), f'type "{TYPED}"\ndone "ok"\n', during=restore)
    assert (typed, result.status) == (TYPED, "done")
