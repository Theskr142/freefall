# Freefall on Windows 11: port status and plan

Branch: `windows-port`. Base: `278430a` (v0.3.0).

## What is in the repo

| Part | macOS | Windows |
|---|---|---|
| Brain (`src/freefall`, Python) | yes | yes: same code; `pywin32` by marker, `pyobjc` only on darwin, lock with `msvcrt` |
| Menu bar app (`app/`, Swift/SwiftUI/AppKit) | yes | **no**: depends on AppKit, ScreenCaptureKit, AX, CGEvent, Keychain, AVFoundation |
| Native client | inside the Swift app | `clients/windows` (Rust): WGC + D3D11 + WIC for capture, UI Automation, `SendInput`, low-level hooks |
| Packaging | DMG (`scripts/build_dmg.sh`) | WiX 5 MSI (`clients/windows/packaging/build-msi.ps1`) |
| Development flow | `Makefile` (bash, `make app`, `make brain`...) | **was missing**: no `make` on Windows |

Mac-specific and not yet available on Windows: the GUI (onboarding, popover,
settings, "buddy" overlay), push-to-talk and Live voice from the app, Drive mode (it needs a
consent UI; the binary refuses it, TODO in `clients/core/src/runner.rs`),
key storage in the Keychain, app auto-update.

## Plan (short)

1. Clone, install Rust (rustup, MSVC already present) and the brain in a venv (Python 3.13, `uv`).
2. Build `freefall-windows` and pass the Python and Rust tests on this machine.
3. Fix whatever fails on Windows.
4. Add `scripts/windows/dev.ps1`: the equivalent of the Makefile targets for working from source.
5. Verify for real: brain + real client against an app (capture, UIA, model plan), and the desktop e2e tests.

Second phase: fix the flaky test, build the MSI and a native GUI (`freefall-tray`).

## Windows GUI: `freefall-tray` (why plain Win32)

The Mac app is a menu bar app (SwiftUI/AppKit). Its Windows counterpart is a notification
area icon with a menu, a task window and a settings window.
Chosen technology: **Win32 directly from Rust with the `windows` crate** that the client already
pins (`=0.62.2`); only two *features* are added (`Win32_UI_Shell`, `Win32_Security_Credentials`).

- No new crate: the project pins and audits every dependency (`Cargo.lock`, cargo-deny).
  egui/eframe, Tauri or slint would add dozens of crates.
- No extra runtime: no WebView2 (Tauri) and no .NET (WPF/WinUI). A small `.exe` next to
  `freefall-windows.exe`, with the CRT statically linked like the client, fits in the same MSI.
- No duplicated safety logic: each task runs `freefall-windows`, so consent, the notice of
  what is shared, Private mode, Esc x2 and the brain's owner proof stay in one place. What can
  be decided is in `clients/windows/src/tray.rs` (tests on any OS); `src/bin/tray.rs` only
  makes the Win32 calls.

What it does: it starts a brain with an owner token (the MSI's Python, or `FREEFALL_PYTHON` in a
checkout) and hands it to each run. The task window has text, mode (Dry-run,
Background, Guide), an app for Private mode, Run/Stop and a log. Before each task it does a
connection check and asks in a dialog, naming the services the brain reports.
Settings: model `vendor:model` (in `%APPDATA%\Freefall\tray-provider.txt`) and the API key
in Windows Credential Manager (never in a file); saving restarts the brain.
One instance per user. In the MSI: Start menu entry "Freefall (tray)".

Remaining differences from the Mac app: no guided onboarding, no "buddy" overlay, no
history; windows have no DPI scaling of their own (Windows scales them). Voice, Live and Drive: see below.

## Voice, Live and Drive (third phase)

How it fits the brain (which already supported everything; the client was missing):

| Piece | Protocol | Client (`clients/core`) | Windows | Tray |
|---|---|---|---|---|
| Push to talk | `audio_in` PCM16 24 kHz + `input.audio.end` | `--voice` (mic until Enter), `--voice-file WAV`; prints `task:` with the transcript | shared-mode WASAPI with Windows format conversion (`win/audio.rs`) | Talk button / Ctrl+Shift+Space; another press sends |
| Live | `live.start`/`live.stop`, `live.state`, `live.transcript`, `voice_out` | `--live [--live-provider] [--speak]`: mic + frames at the brain's fps, transcripts, voice through the speaker | WASAPI mic and speaker | Live / Stop Live button, Speak checkbox, model and key in Settings |
| Drive | `mode: drive`, `drive_consent` | `--mode drive --drive-consent`; `open` opens apps, folders and URLs (`ShellExecuteExW`, no arguments) | tagged `SendInput` (already existed) | its own notice dialog before each Drive task |
| Confirmations | `confirm.request` / `confirm.reply` | `--confirm ask`: a `confirm-request:` line and `yes` on stdin; silence = no | — | each one is a Yes/No dialog (No by default) |

The MSI now includes the `local-stt` extra (onnxruntime, onnx-asr, numpy; hash-pinned in
`scripts/brain-lock-windows.txt`) like the Mac DMG, so Talk works without a key using
an on-device model (`freefall speech-model install whisper:small`).

Brain bug found and fixed: on Windows, a brain started by an app
(`FREEFALL_EXIT_WITH_APP=1`) watched its stdin with a blocking read; with a local speech model,
loading numpy's DLLs got stuck behind that read with the loader lock held and the next
`import` hung: Live never started from the client or the tray.
Windows now polls the pipe with `PeekNamedPipe` (`src/freefall/cli.py`, new test).

External problem, fixed here: the local models `parakeet:v3` and `canary:180m-flash` were pinned to
Hugging Face revisions that return 404. Both have new pins (#2147). Canary's files are other ones
now, so a computer that has it downloads it once more. `whisper:small` and `whisper:turbo` always did.

## Verification results (Windows 11 Home 10.0.26300, 1920x1080)

Tested on this machine:

- Rust 1.100 (rustup) + MSVC 14.44: `freefall-windows`, `freefall-tray` and `freefall-fixture` build;
  `cargo clippy -D warnings` and `cargo fmt --check` are clean on `freefall-windows`.
- Rust tests for the whole workspace: 328 ok, 0 failures (plus 5 new ones for `tray`).
- Desktop e2e (`dev.ps1 e2e`, one process per test as in CI): 4/4 ok (WGC capture, UI Automation in Private mode, Esc x2 hooks, Drive in the backend).
- Python tests: the full suite at the end of this phase had no failures (about 4,955 ok and 118 skipped, counted from the progress output). Two were fixed:
  - `test_acting_lock`: a real Windows bug. Windows releases a dead process's lock a few
    milliseconds later, so it now retries for up to 0.5 s before refusing.
  - `test_gate_backtracking`: the 10 ms cap was set on an M-series Mac; here the `deny` check takes
    6.8 ms on normal text and 9 ms in the worst case (linear). The cap is now
    `max(10 ms, 4 x the same check on normal text of equal length, measured right beside it)`.
    The growth checks and the 200 ms abort are unchanged; a regex with real backtracking
    still fails (checked). It takes 3.5 min.
- `freefall doctor` and `freefall serve` work. Real client + brain with local Ollama
  (`qwen2.5-coder:1.5b`) against the fixture app in dry-run: it plans and runs 2 commands.
- **MSI**: `build-msi.ps1` builds `Freefall-0.3.0-x64.msi` (30 MB, unsigned) with the per-user
  .NET 8 SDK and WiX 5.0.2. A new certificate had to be pinned: on Windows
  10.0.26300 the system catalog signs `vcruntime140*.dll` as "Microsoft Windows" under
  *Production PCA 2026* (chain up to Microsoft Root CA 2010; the embedded signature is the one already pinned).
  `check_msi.py tables`: complete package (includes `bin\freefall-tray.exe`).
- **Install**: without administrator rights a per-machine install is not possible (UAC). It was
  verified with an administrative extract (`msiexec /a`, no admin) and by running from that
  layout: the client starts the MSI's embedded Python 3.13.17 in 2.8 s, the brain is
  verified by token and the connection check passes.
- **GUI**: `freefall-tray` (debug and from the extracted MSI) starts the brain with the model from
  settings, shows the log, asks for consent, runs the task in Private mode
  on the fixture with a verified brain and stops/ends it; Quit closes the brain. A
  full-screen dry-run task launched by hand from the tray finished with `Done.`.
  The last task stopped at the model call because Ollama was no longer running.

Verified in the third phase (voice, Live, Drive):

- **Voice**: a spoken WAV (Windows TTS voice) through `--voice-file` against a real brain with
  local `whisper:small`: transcribed as "Open the file menu in Notepad." and the task
  runs. With the real microphone (`--voice`) and from the tray (Talk → Send): WASAPI captures
  audio (26,369 samples in 1.11 s in the desktop test), whisper transcribes what it hears
  in the room and the task starts. With no speech, the brain answers "No speech heard".
- **Live**: with the brain's `fake` model and the real microphone, from a terminal and from the
  tray: it starts (`live: on`), the model hears the turns, and Enter / Stop Live stops it.
  Speaker: a barely audible tone plays without error (desktop test).
- **Drive**: desktop test with real `SendInput`: click the fixture's field, type
  "hello drive" and click the button; the fixture receives it. `open` launches the fixture through the shell
  and refuses `cmd`. In the tray: the Drive notice appears before the consent.
- **Confirmations**: the brain really asked "key enter (the focused element is unknown)";
  in a terminal `yes` approves it and silence denies it; in the tray two dialogs appeared,
  were accepted and the task finished (`Done.`).
- **MSI with all of this** (72 MB, up from 30 MB because of local speech): `check_msi.py tables`
  complete; extracted without admin, the embedded Python imports onnxruntime 1.23.2; the installed
  client starts its brain, transcribes the spoken WAV with local whisper (and then asks for the
  OpenRouter key, correct without a key) and runs Live with the `fake` model; the installed tray
  starts and stops Live. `pyreadline3` (a Windows-only humanfriendly dependency) had to be pinned;
  the build's strict dependency check caught it.
- Tests: Rust core 68 + 26 (session) + e2e against the real brain (voice and Live), Windows
  client 94, desktop e2e 8/8 (mic, speaker, Drive, open included); Python: the packaging
  tests and the new stdin-watcher test.

Not tested (hardware, keys or admin):

- Live with a real model (Gemini Live, OpenAI Realtime, Qwen): there are no keys here; and so
  the model's voice through the speaker in a real conversation.
- Hosted speech-to-text (OpenAI, Gemini, Deepgram): no keys; only the local one was tested.
- A real planner in Drive: the brain never lets a scripted model drive
  (`scripted_ok`), and there are no keys; Drive was tested with an in-memory brain that sends
  the commands.
- Per-machine install with `check-msi.ps1` (needs admin: Apps, PATH, Start menu,
  uninstall); the MSI is checked with an administrative extract.
- Screen readers on the GUI; elevated windows (Esc x2 does not reach an administrator
  window, a known Windows limitation).

## Open items

- Hold to talk (like Ctrl+Space on Mac): the tray uses press/press again,
  because `RegisterHotKey` does not report the release; it would need its own keyboard hook.
- On-device voice fallback when the brain cannot transcribe (`speech_fallback`;
  on Mac Apple's voice does it): there is no equivalent on Windows yet.
- On-screen drawing (`draw`), the pointer overlay in Guide mode, and the Linux client without a
  microphone (only `--voice-file` there).
- In the GUI: onboarding, history, pointer overlay (Guide mode), own icon, DPI.
- Code signing of the MSI and the `.exe` files.
