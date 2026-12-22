# Freefall for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. One binary, `freefall-windows`, talks to the brain over the loopback
WebSocket like the macOS app does.

```
freefall-windows --version       # full installed client version, no brain or capture
freefall-windows [--brain ws://127.0.0.1:8765/v1/session]
                 [--text "..." | --voice | --voice-file WAV | --live [--live-provider SPEC] [--speak]]
                 [--mode dry-run|background|guide] [--private APP]
                 [--seconds N] [--confirm deny] [--yes]
freefall-windows --fake ...      # fake backends, any OS: nothing captured or touched
freefall-windows --list-apps     # local executable names for --private
```

- **Push to talk** (`--voice`): the default microphone (WASAPI, PCM16 24 kHz
  mono) streams to the brain until Enter; the brain transcribes it (a hosted
  speech-to-text you named, or a model on this computer such as
  `whisper:small`, `freefall speech-model install whisper:small`) and starts
  the task, printed as `task: ...`. Only Enter sends it: 110 s without Enter,
  or a microphone that fails, starts nothing and says so. `--voice-file` sends
  a WAV shorter than 110 s instead. A spoken "stop" stops like Esc twice.
- **Live** (`--live`): the screen and the microphone stream to the Live model
  (`--live-provider`, e.g. `gemini-live:gemini-live-1`; it needs its key),
  which talks back (`you:` and `live:` lines, its voice on the speaker with
  `--speak`) and acts through the same commands as a task, until Enter, Esc
  twice or `--seconds`. Talk over it, or say "stop", and it goes quiet.
- **Drive** (real clicks and keys with `SendInput`) is refused in this
  community build, with or without `--drive-consent`.
- **Guide** (`--mode guide`) shows you what to do, and can open an app you
  agree to. It never clicks or types. Name the app in your request ("open
  Calculator and show me how to add"). Freefall asks in a small box, opens the
  app only when you choose OK, and does that once per run. The apps are the
  same as for `--open` below. It opens nothing with `--private`, or while
  Freefall runs as administrator.
- **Confirmations** are all denied in this community build, and
  `--confirm ask` and `--ask-aloud` (questions read aloud and answered by
  voice) are refused. The tray can ask in Background mode, when you turn that
  on in its Settings.

If a dry-run reports `bad_command: interrupted by the user`, look for a
line such as `dry-run: a mouse click interrupted the preview`. The input
monitor can cancel a queued command before the client parses it: a click,
a scroll or a key press does (moving the mouse alone does not, on Windows).
Retry without clicking, scrolling or typing after launch. The `--fake`
client has no input monitor.

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The taskbar
and the desktop are never part of an app, so `--private explorer` binds a File
Explorer window and shares neither. Background
mode needs `--private APP`: it only acts on the bound app, and a full-screen
session binds none. The client prints what it shares before the first
frame, and Windows draws its yellow capture border around it while the run
lasts. `--private WindowsTerminal` is refused: its tabs can hold other
programs, so the agent could see or type into the wrong one. Start a shell in
a console window of its own (`conhost.exe powershell`) and name the shell.
A Store app is found by its own executable (`Notepad`, `CalculatorApp`), not by
ApplicationFrameHost, which draws every Store app's frame:
`--private ApplicationFrameHost` is refused for that reason. When no window
matches, the error lists the visible windows it considered (title, executable
file name, and why each did not count); titles can name your files, so edit
them before sharing that list.
Esc twice stops everything.

`--private` also takes the usual name of a common app when its executable has
another one, e.g. `Word` for WINWORD.EXE or `Calculator` for CalculatorApp.exe.

If port 8765 is in use or Windows keeps it, the Start menu launcher tries local
ports 8766 through 8775 for its own brain, then any free one. It prints the port it chose and checks
the brain's identity before sending a task.

To find the executable name for an app such as Calculator, open its window
and run `--list-apps` on its own. Use the name you see in the next command.

```powershell
freefall-windows --list-apps
freefall-windows --private CalculatorApp.exe --mode guide --text "Where is the square root button?"
```

The list prints one name per line, once per app. It omits minimized windows,
Windows Terminal, the shared Store app frame host and names with nonprinting
characters that the brain rejects. Listing starts no brain or capture. It
never prints window titles or full paths.
The next run resolves the topmost instance again, so bring the window you
want to the front first if several instances are open.

`--open` opens one app from the Start menu, without a brain, a model or the
screen. It asks first, with the name the Start menu shows:

```powershell
freefall-windows --open Calculator
```

It knows everyday apps such as Calculator, Notepad, Edge, Chrome, Word and
Spotify. Use the exact Start menu name; `Edge` and `Calc` work too. On a
Windows in another language, the apps that come with it open by their name
there and by their English one (`Rechner` or `Calculator`). To add an app,
write its Start menu name on a line of its own in
`%USERPROFILE%\.freefall\open-apps.txt`. Command lines, system tools and File
Explorer do not open, even when they are in that file. Nothing opens while
Freefall runs as administrator, because the app would get the same rights.

Command results and replies go to stdout. The exit status is 0 when the task
is done, when you stopped it with Esc twice, or when there was no `--text`
(a connection check); 1 when the brain stopped the task, `--seconds` ran out
first or the run failed (no brain, for one), with the reason on stderr; 2 for bad arguments, including a blank
`--text`. The Linux client (`freefall-linux`) shares this runner.

A connection check can succeed before the brain needs a model. If a task
reports `missing_model`, set `FREEFALL_PROVIDER` in the brain's environment
to the vendor and model ID together (for example, `gemini:<model-id>` with
your actual model ID), then restart the brain. `--fake` replaces the client
backends only. The brain still uses the configured provider.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## The tray app

`freefall-tray` (Start menu: "Freefall (tray)") puts Freefall in the
notification area, like the Mac menu bar app: a task window (task, mode,
Private app, Run and Stop, a log) and Settings (the planner as
`vendor:model`, and its API key, kept in Windows Credential Manager under
`Freefall/<KEY_ENV>`, never in a file). It starts one brain with an owner
token and runs each task with `freefall-windows` next to it, so consent,
the disclosure, Private mode, Esc twice and the owner proof are the client's.
Before a task it runs a connection check and asks, in a dialog, with the
hosted services the brain named; Enter alone answers No there. One task at a
time: a second press while one is being checked, asked about or running
starts nothing. Stop (and Quit,
or saving Settings) ends it at any of those points, so a task you stopped
before it started never starts. If its brain stops, the tray says so, shows
the brain's last lines and starts it again with your Settings, once in five
minutes. It does the same when its brain is there and does not answer two
connection checks in a row. Until it is ready no task starts: the clients it runs
(`FREEFALL_RUNNING_BRAIN_ONLY`) never start a brain of their own, which
would not have your planner. The log keeps the latest 150,000 to 200,000
characters. Talk (or Ctrl+Shift+Space) records from the moment the status says
Listening until it is pressed again, which sends it. Nothing else sends it:
after 110 s it is dropped. When another program has that key, a notice says
so; Talk is in the icon's menu too. While the tray runs, that key does not
reach other programs: Word uses it for a space that keeps two words on one
line, VS Code to show a function's parameters. "Open an app" in that menu
lists the apps `--open` knows that are on this PC, and asks before it opens
one; Enter alone answers Cancel. It needs no brain and no model. Live runs
until it is pressed again; Drive is not
offered; each confirmation the brain asks for is denied, as in the headless
client, until you turn on Background questions in Settings. Then, in Background
mode, what you asked Freefall to send goes out by itself after a few seconds,
and it asks you before other steps that need a yes. A small window in the
corner says what will happen and Freefall reads it aloud. Say yes or no, or
use its buttons. It never takes the keyboard: to answer with the keys, choose
"Answer the question" in the icon's menu. Nothing goes by itself while the
window is covered, the PC is locked or your pointer is in the window, unless
you heard the question to its end and the microphone is on. No answer means
no. Settings also hold the Live model and its key, and the speech-to-text
for Talk. For a follow-up ("April" after "March or April?") the tray sends
your last three requests and Freefall's answers along with the next one, and
the dialog says so. They are kept in its memory only, for 30 minutes at most,
and forgotten when you change the mode or the app, save Settings or quit, and
when the brain names other services. Requests to work in one app stay with
that app. Only your words and Freefall's answers are kept: no picture of the
screen, though an answer can repeat something Freefall read for you, and
nothing of Live. The menu's "Start when
I sign in" is off until you turn it on: it adds the tray to your own sign-in
apps (your user's Run key, listed in Task Manager's Startup apps). At
sign-in only the icon appears; click it for the task window. While that
window is closed, a notice from the icon says when to speak, and when a
request ends or cannot start, never what the answer was. An update installed
while the tray runs closes it and brings its icon back. Uninstalling
Freefall takes it away for the user who uninstalls. Plain Win32 through
the pinned `windows` crate; decisions in `src/tray.rs`. From a source
checkout, set `FREEFALL_PYTHON` to a Python with the brain installed
(`scripts\windows\dev.ps1 setup`, then `.venv\Scripts\python.exe`).

## Check screen capture without sharing a frame

Run `freefall-windows --check-capture` on its own in a terminal on the
signed-in Windows desktop. It checks the Windows session and calls
`GraphicsCaptureSession.IsSupported()` just as a real run does. It starts
no brain, installs no input hooks and captures no pixels.

- Exit 0 means Windows reports support. Opening a particular window or
  monitor and receiving a frame are separate steps that this check skips.
- Exit 1 prints the reason. For `0x80070005` (access denied), repeat the
  check from a normal terminal on the signed-in desktop if the first run
  was in a restricted environment. If it still fails on a managed PC,
  ask the administrator whether screen capture is allowed. Include the
  error code and where you ran the check in a bug report.
- Exit 2 means the check was combined with another argument.

A connection check without `--text` and a run with `--fake` both use
simulated capture, so either can succeed when Windows denies the check.

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG | `frame.rs` (crop, fit the longer edge to 1920) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target | `frame.rs` (composite), `winlist.rs` (paint order) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (mouse and wheel go to the window at the point when it is the target's, else, when another window covers it, to the target's own window there, found with `winlist::window_at` and `ChildWindowFromPointEx`, never to one its app has switched off behind a dialog; keys go to the window Freefall last acted in: its focused control, or, when Windows reports none because the app is in the background, its caret window, the control Freefall last clicked or typed in, then its active window; with the focus in another window of the app nothing is posted and the line ends with `other_window`). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`window_at`, `window_for_keys`, `control_for_keys`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; typed text goes one character per call with a 15 ms pause at every length (one burst lost and repeated characters in Windows 11 Notepad, and squeezing long lines down to 6 ms still corrupted 2,000-character runs, public #939); the brain refuses a Drive `type` line over 1,000 characters (about 15 s) and tells the model to split it; before each character after the first, a user key or button press, a scroll, lost hooks, a held modifier or another window in front stops the line and lets go of held keys; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `pace_typing`, `modifier_guard`, `require_on_target`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; the session polls them between brain messages and before every command; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

Esc twice stops the session in every mode. In dry-run, moving the mouse alone
lets the preview continue. Clicking, scrolling or pressing a key can still
interrupt it. A `type` command only plans the text and sends no keystrokes.
In Drive, user input during a command or while the
agent holds a key or button cancels the rest of the batch and releases held
keys. Background and Guide let you keep working.

Esc twice may not reach Freefall while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. Click a normal window first, or close the
terminal running `freefall-windows`. The client says so before the first frame.

In Background mode, if Windows reports that an element takes no text
before an insert starts, Freefall waits up to five seconds for a newer
frame and an updated or reconfirmed element list. If either is missing,
the task stops. Otherwise the planner can choose a different field on
its next turn. The client never automatically resends
the text. An error during the write still stops the task because some
text may already have reached the app.

This community build refuses Drive, with or without `--drive-consent`. The
drive fixes above are tested with fakes on any OS and by
`tests/e2e_windows.rs` (`drive_session_clicks_and_types_with_send_input`:
SendInput clicks and typing into the fixture app), not yet with a real
planner on a real desktop.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2), so global points are
physical pixels and every display reports scale 1. Full-screen capture uses
the primary monitor (display 1). At startup, `--private APP` picks the monitor
showing the largest part of the app's topmost visible window. It stays on
that monitor for the session. If you move the app to another monitor, start
a new session there. If the selected display moves, changes size or disappears
during a capture, Freefall stops before sending that frame. Retry the task
after the display layout settles.

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`tests/e2e_windows.rs` runs on a real Windows desktop only (the
`windows-latest` CI job sets `FREEFALL_WINDOWS_E2E=1`): it starts the brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc.

The tray's `desktop::` tests (`src/bin/tray.rs`) open real message boxes and
need the same variable; the same CI step runs them.

## Windows CI coverage

The [CI workflow](../../.github/workflows/ci.yml) runs Clippy and the Rust
client tests on a Windows runner, then the desktop end-to-end tests against
the fixture app: capture, UI Automation and the hooks. The separate `msi` job
builds the installer, then installs, checks and removes it.

Try the release on your own setup and report differences, especially for
particular apps, Windows versions and display configurations.

## Packaging

`packaging/build-msi.ps1` builds `Freefall-<version>-x64.msi` (WiX 5, pinned):
the release client in `bin\` (added to PATH), the python.org Windows
embeddable Python in `brain\python\` (version and SHA-256 pinned in the
script), the brain and its dependencies next to it, `freefall-brain.cmd`
to start it on loopback, and `freefall.cmd`, the Start menu entry. Only
`bin\` goes on PATH, so `bin\freefall-brain.cmd` runs the brain launcher one
folder up: `freefall-brain.cmd` (arguments pass through, e.g. `--port 8799`)
and `freefall-windows` both work by name in a new terminal (public #1105).
`bin\freefall.cmd` runs two commands of the installed copy, `freefall
speech-model install whisper:small` (before Talk uses that model) and
`freefall doctor`, and refuses any other.

- **Started by hand.** `freefall-windows` run from a terminal, without
  `--fake`, starts the bundled brain itself when nothing listens at `--brain`
  (public #1213: it used to stop at "connection refused"). It finds the brain
  one folder above its own `bin\` (`brain\python\python.exe`), runs it the
  way `freefall-brain.cmd` does on the `--brain` port, waits up to a minute
  for it to listen, prints its notes (a missing model key, for one), and
  stops it when the run ends; the brain also exits when the client's pipe to
  it closes. If the brain exits before it listens, never listens, or dies
  during the run, the error ends with the brain's own output, one `brain:`
  line each. `--fake` never starts one (it is the Start menu entry's check),
  and a client outside an install adds how to start a brain to "cannot reach
  the brain".

  When starting a brain by hand, pass its printed WebSocket URL to
  `--brain`. For example, to check an IPv6 loopback connection on a free
  port, run `freefall-brain.cmd --host ::1 --port 8799` (from source,
  `freefall serve --host ::1 --port 8799`). In a second terminal run
  `freefall-windows --fake --brain ws://[::1]:8799/v1/session`. The brackets
  belong only in the URL. Passing just `--port` leaves the brain on IPv4.

- **The brain proves it is ours.** A brain the client or the Start menu entry
  starts gets a fresh 32-byte owner token in `FREEFALL_OWNER_TOKEN` (the
  entry makes it with the bundled Python). Every client run sends a fresh
  nonce and HMAC-SHA256(token, "freefall owner app\n" + nonce) in
  `session.create` and needs HMAC-SHA256(token, "freefall owner brain\n" +
  nonce) back in `session.created`: the Mac app's handshake. Until then the
  client acts on nothing the brain sends (no command, element table or
  confirmation reply), and without it the run stops with "brain not
  verified" before any frame. The token never crosses the socket. If another
  program (not a Freefall brain) holds the asked port, the client starts its
  brain on the next free one, up to 10 ports on. A brain started by hand
  (`freefall-brain.cmd`, no token) is used as it is, and the run prints
  "brain not verified: this launch did not start the brain".

- **A second launch.** A brain started with a token serves only the
  Freefall that started it. A second Start menu launch, or
  `freefall-windows` in a terminal, while that brain runs is refused by
  it: the client says "another Freefall is running ... Close that Freefall
  first (on Windows, the "Freefall brain" window on the taskbar)" and exits
  3, and the Start menu entry prints "Freefall is already running" at once
  instead of waiting a minute for a second brain that cannot get the port.
  If the first launch's brain window was closed, `freefall-windows` starts
  its own brain with a fresh token.

- **Keys and hosted services.** The brain the client or the Start menu entry
  starts keeps the keys set in the shell (that is where the planner's key
  lives on Windows), but runs with `serve --only-named-hosted`: the safety
  check and speech-to-text use a hosted model only when you named one
  (`decider` / `stt` in the brain's config file, `FREEFALL_DECIDER` /
  `FREEFALL_STT`, or `--decider` / `--stt` to `freefall-brain.cmd`).
  Otherwise the safety check is the offline `local` checker and push to talk
  is off, even with `OPENAI_API_KEY` set, and the brain prints a `note:`
  saying so (public #1250). Every run then prints which hosted services the
  brain sends the screen, text or audio to, from its `session.created`, for
  example `hosted services the brain sends screen, text or audio to:
  Anthropic (planner)`. A self-hosted server is named when its
  `FREEFALL_<VENDOR>_BASE_URL` in this shell is not loopback; an
  OpenAI-compatible server without one is named as "set in the brain's
  config". `freefall-brain.cmd` run by hand does not add the flag.

- **What a user sees.** The installer shows the license, its progress and a
  last page that says where Freefall was installed and that it is in the
  Start menu (WiX's UI extension, pinned to the WiX version). The Start menu
  entry "Freefall" (all users) runs `freefall.cmd`. It first says that the
  Windows preview plans each task and shows what it would do, and does not
  click or type yet. It starts the brain in its own minimized window through
  `freefall-brain.cmd`, unless a brain already answers. It waits up to a
  minute for the connection check to pass (`freefall-windows --fake` with no
  task: fake backends, so the check installs no input hooks and captures no
  screen), then asks for tasks and runs each one with `freefall-windows` in
  dry-run. `cmd.exe` runs both launchers, so no new program ships for them;
  the build writes them with CRLF line ends. Apps and features lists Freefall
  with links to the project and its issues, and removes it.
- **Installing over another Freefall.** A community build replaces an
  installed Freefall of the same or an older version, official or community,
  and keeps your settings. The other way round is different: before you
  install an official release with the same version number as your community
  build, remove the community build first (Settings, Apps, Installed apps,
  Freefall). To go back to an earlier community build, remove the newer one
  first, too.
- **Package check.** Before installing anything, the `msi` CI job and the
  release job run `scripts/ci/check_msi.py tables` on the built MSI. It reads
  the MSI's own database and fails unless it ships `freefall.cmd`, both
  `freefall-brain.cmd` copies, the client, the brain's `python.exe` and
  `LICENSE.txt`, the Start menu entry running `freefall.cmd`, the PATH entry,
  the setup pages, the upgrade code and the rule that replaces an installed
  build of the same version. The v0.2.0 MSI had no launchers, no
  Start menu entry and no setup pages (public #1440, #1462). The same script
  runs locally with msitools: `python3 scripts/ci/check_msi.py tables <msi>`.
- **No Visual C++ runtime needed.** The client links the C runtime in
  (`+crt-static`): a clean Windows has no Visual C++ runtime, and the
  v0.2.0 client needed `VCRUNTIME140.dll`. The CI runners have that runtime,
  so the build checks the client's imports (`check_msi.py imports`) instead.
- **Install check.** The `msi` CI job and the release job run
  `packaging/check-msi.ps1` on the runner after the build. It installs the
  MSI silently and checks the Apps and features entry (name, version,
  publisher, uninstall command), the Start menu entry and its target, the
  installed files, that the installed brain imports, and, with the PATH a
  new terminal gets, that `freefall-brain.cmd` and `freefall-windows` are
  found by name and the brain launcher returns help. The installed client
  checks the installed brain over loopback with `--fake`, a fresh temporary
  profile and no task or screen capture. That checks binary readiness, not
  activation from the Start menu. The script attempts uninstall even if a
  check fails and verifies that the entry, Start menu link, folder and PATH
  entry are gone.

- **Signed Python.** Windows Smart App Control, which runs only signed or
  reputable code, blocked the unsigned `_asyncio.pyd` and `_overlapped.pyd` of
  the earlier standalone CPython, so the brain could not start (public #810).
  python.org's embeddable Python is signed, and the build fails unless every
  `.exe`, `.dll` and `.pyd` in it has a valid signature from an exact,
  expected signer, matched by certificate thumbprint and common name: the
  Python Software Foundation for everything except `vcruntime140.dll` and
  `vcruntime140_1.dll`, which are Microsoft's: their own signature ("Microsoft
  Windows Software Compatibility Publisher"), or the Windows system catalog's
  ("Microsoft Windows"), which Windows can report instead because it ships the
  same DLLs. The SHA-256 pin on the archive fixes the files themselves. A
  failed check lists every file that did not match.
- **Hash-locked dependencies,** as the macOS DMG does: every dependency is an
  exact pin in `pyproject.toml` (with `pywin32`, mcp's Windows-only
  dependency, under a `sys_platform == 'win32'` marker), installed from
  `scripts/brain-lock-windows.txt` (`python3 scripts/dmg_brain.py lock`
  regenerates it with `uv pip compile --python-platform x86_64-pc-windows-msvc
  --generate-hashes`) with `--require-hashes --no-deps`, wheels only, from
  PyPI only, with `PIP_CONFIG_FILE` set to the null device and no `PIP_*`
  variable from the build machine. The build fails if the lock and the pins
  differ or if pip installed anything that is not an exact pin. The embeddable
  Python has no pip, so a host Python of the same minor version installs into
  its `Lib\site-packages` through a throwaway build venv, and the brain itself
  is built offline (`--no-build-isolation --no-index`) with the locked
  setuptools.
- **Only what the brain runs,** as the macOS DMG does (`PRUNE_SITE` in
  `scripts/dmg_brain.py`). setuptools is left out after the build: its
  unsigned launchers would ship, and its `distutils-precedence.pth` would run
  at every brain start. Of pywin32 only what mcp imports stays: `pywintypes`,
  `win32api`, `win32con` and `win32job` (with `_win32sysloader` and the
  pywintypes DLL). Pythonwin, COM, ISAPI, the service host, the demos, tests,
  headers and the other extension modules are left out. The build, and the
  install check on the installed copy, import these modules and fail if they
  do not load.
- **Still unsigned:** the client and the compiled parts of some dependency
  wheels (cffi, cryptography, msgpack, pillow, pydantic-core, pywin32,
  rpds-py, websockets). The build prints them; Smart App Control judges those
  by reputation.
- **Isolated brain:** `freefall-brain.cmd` runs `python.exe -I -B`, so user
  site-packages, `PYTHONPATH` and `PYTHONUSERBASE` cannot load code into it.
- **No build-machine paths:** the client is built with `--remap-path-prefix`
  for the checkout and the cargo home, pip installs with `--no-compile`,
  `direct_url.json` and the console-script launchers are removed, byte-code is
  compiled once with
  `python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
  and the build fails if any staged file still names the checkout, the stage
  folder or the cargo home.

It builds a file; it does not sign, upload or publish. The `msi` CI job runs it
on every pull request, with Python 3.13 as the host.

```
pwsh clients/windows/packaging/build-msi.ps1 -HostPython python
```
