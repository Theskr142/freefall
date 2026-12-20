"""Synthetic records and controls only. Never start a tray or access a desktop here."""

import json
import shutil
import subprocess
from pathlib import Path

import pytest

REPLAY = Path(__file__).resolve().parents[1] / "clients/windows/packaging/check-tray-replay.ps1"
SHELL = shutil.which("pwsh") or shutil.which("powershell.exe")
START = {"type": "task_start", "mode": "dry-run"}
TURN = {"type": "turn", "context": "Task: Control fixture"}
DONE = {"type": "run_done", "status": "done", "summary": "fixture complete"}


@pytest.mark.skipif(not SHELL, reason="needs PowerShell")
def test_tray_replay_requires_only_the_control_to_run(tmp_path):
    cases = [
        ([], 0, True),
        ([START, TURN, DONE], 1, True),
        ([START, TURN, DONE], 0, False),
        ([], 1, False),
        ([START, TURN], 1, False),
        ([START, TURN, DONE, START], 1, False),
        ([START, {**TURN, "context": "Decline fixture"}, DONE], 1, False),
        ([{**START, "mode": "guide"}, TURN, DONE], 1, False),
        ([START, TURN, {**DONE, "status": "stopped"}], 1, False),
        ([START, TURN, {**DONE, "summary": "other"}], 1, False),
    ]
    for i, (events, _, _) in enumerate(cases):
        folder = tmp_path / str(i)
        folder.mkdir()
        (folder / "probe.jsonl").touch()
        (folder / "session.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events), encoding="utf-8")
    check = tmp_path / "check.ps1"
    check.write_text(
        """param($Helper)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. $Helper
"""
        + "".join(
            f"$ok = $true\ntry {{ Assert-ReplayTasks (Join-Path $PSScriptRoot '{i}') {expected} }} "
            f"catch {{ $ok = $false }}\nif ($ok -ne ${str(passed).lower()}) {{ throw 'case {i}' }}\n"
            for i, (_, expected, passed) in enumerate(cases)
        ),
        encoding="utf-8",
    )
    subprocess.run(
        [SHELL, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", check, REPLAY],
        check=True,
        timeout=20,
    )


@pytest.mark.skipif(not SHELL, reason="needs PowerShell")
def test_tray_replay_finds_a_nonempty_static_and_checks_its_text(tmp_path):
    check = tmp_path / "question.ps1"
    check.write_text(
        r"""param($Helper)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. $Helper
# Same managed string parameter as the installer. A blank icon precedes
# the disclosure, which cannot match an empty title filter.
Add-Type -Namespace FreefallCheck -Name User32 -MemberDefinition @"
public static IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title) {
    if (parent != (IntPtr)10 || cls != "Static") throw new Exception("wrong lookup");
    if (after == IntPtr.Zero) return (IntPtr)11;
    if (after == (IntPtr)11 && title == null) return (IntPtr)12;
    return IntPtr.Zero;
}
"@
function Read-ReplayText([IntPtr] $Window) {
    if ($Window -eq [IntPtr]12) { return "Local only.`n`nStart?" }
    return ""
}
Assert-ReplayQuestion ([IntPtr]10) "Local only. Start?"
try {
    Assert-ReplayQuestion ([IntPtr]10) "Some other recipients. Start?"
    throw "unexpected disclosure accepted"
} catch {
    if ($_.Exception.Message -notlike "sharing disclosure differs*") { throw }
}
""",
        encoding="utf-8",
    )
    subprocess.run(
        [SHELL, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", check, REPLAY],
        check=True,
        timeout=20,
    )
