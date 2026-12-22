"""What a Windows user sees after installing the MSI (public #920, #925).

The v0.2.0 MSI had no setup screens and no Start menu entry: it copied files
to Program Files and added bin\\ to PATH, so to a new user it looked like
nothing happened. The installer now shows the license, its progress and a
last page that names the install folder; a Start menu entry starts the brain
and asks for tasks through a cmd launcher (no new program); and Apps and
features lists Freefall. The CI and release msi jobs install the built MSI,
check all of that and remove it (check-msi.ps1). These tests read the files;
the MSI is built and installed on Windows in CI.
"""

import os
import re
import socket
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
PKG = ROOT / "clients/windows/packaging"
WXS_TEXT = (PKG / "Freefall.wxs").read_text(encoding="utf-8")
SCRIPT = (PKG / "build-msi.ps1").read_text(encoding="utf-8")
START = (PKG / "freefall.cmd").read_text(encoding="utf-8")
CHECK = (PKG / "check-msi.ps1").read_text(encoding="utf-8")
TRAY_RS = (ROOT / "clients/windows/src/tray.rs").read_text(encoding="utf-8")
WORKFLOWS = {
    name: (ROOT / ".github/workflows" / name).read_text(encoding="utf-8") for name in ("ci.yml", "release.yml")
}
W = "{http://wixtoolset.org/schemas/v4/wxs}"
UI = "{http://wixtoolset.org/schemas/v4/wxs/ui}"


def wxs() -> ET.Element:
    return ET.fromstring(WXS_TEXT)


def test_the_package_keeps_its_identity():
    pkg = wxs().find(f"{W}Package")
    # The same upgrade code, so a new MSI upgrades the v0.2.0 one in place.
    assert pkg.get("UpgradeCode") == "8CE23E8A-4ACA-422D-93C7-FC73103F1D20"
    assert pkg.get("Scope") == "perMachine" and pkg.get("Name") == pkg.get("Manufacturer") == "Freefall"
    # A build of the same version replaces the installed one too: community
    # builds share upstream's version number. A newer one still refuses.
    upgrade = pkg.find(f"{W}MajorUpgrade")
    assert upgrade.get("AllowSameVersionUpgrades") == "yes"
    assert upgrade.get("AllowDowngrades") is None and upgrade.get("DowngradeErrorMessage")


def test_a_start_menu_entry_runs_the_launcher():
    pkg = wxs().find(f"{W}Package")
    menu = [d for d in pkg.findall(f"{W}StandardDirectory") if d.get("Id") == "ProgramMenuFolder"]
    assert len(menu) == 1
    # "Freefall" runs the launcher; "Freefall (tray)" runs the notification area app.
    comps = menu[0].findall(f"{W}Component")
    targets = {}
    feature = pkg.find(f"{W}Feature")
    for comp in comps:
        (link,) = comp.findall(f"{W}Shortcut")
        targets[link.get("Name")] = link.get("Target")
        assert link.get("WorkingDirectory") == "INSTALLFOLDER"
        key = comp.find(f"{W}RegistryValue")
        assert key.get("KeyPath") == "yes" and key.get("Root") == "HKCU"  # ICE43
        assert comp.get("Id") in {r.get("Id") for r in feature.findall(f"{W}ComponentRef")}
    assert targets == {
        "Freefall": "[INSTALLFOLDER]freefall.cmd",
        "Freefall (tray)": "[INSTALLFOLDER]bin\\freefall-tray.exe",
    }


def test_the_installer_has_pages_and_says_where_freefall_went():
    pkg = wxs().find(f"{W}Package")
    assert pkg.find(f"{UI}WixUI").get("Id") == "WixUI_Minimal"
    rtf = [v for v in pkg.findall(f"{W}WixVariable") if v.get("Id") == "WixUILicenseRtf"]
    assert rtf and rtf[0].get("Value") == "$(var.LicenseRtf)"
    (last,) = [p for p in pkg.findall(f"{W}SetProperty") if p.get("Id") == "WIXUI_EXITDIALOGOPTIONALTEXT"]
    # Set at run time in the UI sequence, so [INSTALLFOLDER] is the real folder.
    assert last.get("Sequence") == "ui" and last.get("After") == "CostFinalize"
    assert "[INSTALLFOLDER]" in last.get("Value") and "Start menu" in last.get("Value")
    assert len(last.get("Value")) <= 120, "the last page has room for about three short lines"


def test_apps_and_features_lists_it_with_links_and_no_modify():
    pkg = wxs().find(f"{W}Package")
    props = {p.get("Id"): p.get("Value") for p in pkg.findall(f"{W}Property")}
    assert props["ARPURLINFOABOUT"].startswith("https://github.com/")
    assert props["ARPHELPLINK"].startswith("https://github.com/")
    # No Modify button: WixUI_Minimal sets ARPNOMODIFY=1 (and so must not be
    # set here, see below); check-msi.ps1 sees the result on Windows.
    assert pkg.find(f"{UI}WixUI").get("Id") == "WixUI_Minimal"
    assert "ARPNOMODIFY" in WIXUI_MINIMAL_502["Property"]


# What <ui:WixUI Id="WixUI_Minimal"/> links in from the WiX 5.0.2 UI extension
# (wixtoolset/wix tag v5.0.2, src/ext/UI/wixlib: WixUI_Minimal.wxs, Common.wxs,
# Common_Platform.wxi for x64, and the dialogs they reference). A symbol defined
# both there and in Freefall.wxs fails the link: public msi job on 3008523,
# "WIX0091: Duplicate Property with identifier ARPNOMODIFY". Taken from the
# sources by following UIRef, DialogRef, Publish and Show references; update it
# when build-msi.ps1 moves to another WiX version.
WIXUI_MINIMAL_VERSION = "5.0.2"
WIXUI_MINIMAL_502 = {
    "Property": {
        "ARPNOMODIFY",
        "BURNMSIMODIFY",
        "BURNMSIREPAIR",
        "BURNMSIUNINSTALL",
        "DefaultUIFont",
        "ErrorDialog",
        "WixUIRMOption",
    },
    "Dialog": {
        "CancelDlg",
        "ErrorDlg",
        "ExitDialog",
        "FatalError",
        "FilesInUse",
        "MaintenanceTypeDlg",
        "MaintenanceWelcomeDlg",
        "MsiRMFilesInUse",
        "OutOfDiskDlg",
        "OutOfRbDiskDlg",
        "PrepareDlg",
        "ProgressDlg",
        "ResumeDlg",
        "UserExit",
        "VerifyReadyDlg",
        "WaitForCostingDlg",
        "WelcomeDlg",
        "WelcomeEulaDlg",
    },
    "TextStyle": {"WixUI_Font_Bigger", "WixUI_Font_Normal", "WixUI_Font_Title"},
    "Binary": {
        "WixUI_Bmp_Banner",
        "WixUI_Bmp_Dialog",
        "WixUI_Bmp_New",
        "WixUI_Bmp_Up",
        "WixUI_Ico_Exclam",
        "WixUI_Ico_Info",
        "WixUiCa_X64",
    },
    "CustomAction": {"WixUIPrintEula_X64"},
    "UI": {"WixUI_Common", "WixUI_Minimal", "WixUI_Minimal_X64"},
}


def test_freefall_wxs_defines_nothing_wixui_minimal_defines():
    assert f'[string] $WixVersion = "{WIXUI_MINIMAL_VERSION}"' in SCRIPT, "re-read the UI wixlib for the new WiX"
    ours = {kind: set() for kind in WIXUI_MINIMAL_502}
    for el in wxs().iter():
        kind = el.tag.removeprefix(W)
        if kind in ours and el.get("Id"):
            ours[kind].add(el.get("Id").split()[-1])
    # SetProperty is a custom action named Set<Id>; the property it sets is not defined.
    clashes = {kind: ours[kind] & WIXUI_MINIMAL_502[kind] for kind in ours}
    assert not any(clashes.values()), clashes
    assert ours["Property"] == {"ARPURLINFOABOUT", "ARPHELPLINK"}, "the check sees our properties"


def test_the_build_pins_the_ui_extension_and_passes_the_license():
    assert '$UiExt = "WixToolset.UI.wixext/$WixVersion"' in SCRIPT
    assert "& $Wix extension add $UiExt" in SCRIPT and "-ext $UiExt" in SCRIPT
    assert '-d "LicenseRtf=$LicenseRtf"' in SCRIPT
    assert "{\\rtf1\\ansi" in SCRIPT and ".Replace('{', '\\{').Replace('}', '\\}')" in SCRIPT


def test_no_new_program_ships_for_the_start_menu():
    # Only the two binaries reported by this Cargo invocation and the license are staged.
    assert SCRIPT.count("cargo build --locked --release --manifest-path") == 1
    assert "--bin freefall-windows --bin freefall-tray --message-format=json-render-diagnostics" in SCRIPT
    assert 'foreach ($Target in @("freefall-windows", "freefall-tray")) {' in SCRIPT
    assert "$_.target.name -ceq $Target" in SCRIPT
    assert 'if ($Paths.Count -ne 1) { throw "cargo did not report exactly one $Target executable" }' in SCRIPT
    assert '$Binaries["$Target.exe"] = $Paths[0]' in SCRIPT
    assert 'foreach ($Exe in @("freefall-windows.exe", "freefall-tray.exe")) {' in SCRIPT
    copied = re.findall(r"Copy-Item -LiteralPath (.+?) -Destination (.+)", SCRIPT)
    assert copied == [
        ("$Binaries[$Exe]", '(Join-Path $Stage "bin")'),
        ('(Join-Path $Root "LICENSE")', '(Join-Path $Stage "LICENSE.txt")'),
    ]
    assert SCRIPT.count("Copy-Item") == 2
    assert 'check_msi.py") imports (Join-Path $Stage "bin\\$Exe")' in SCRIPT
    launchers = '@("freefall.cmd", "freefall-brain.cmd", "bin\\freefall-brain.cmd", "bin\\freefall.cmd")'
    assert f"foreach ($Launcher in {launchers})" in SCRIPT
    assert '($Text -replace "`r?`n", "`r`n")' in SCRIPT, "launchers are written with CRLF"


def test_the_command_the_app_names_works_by_name_from_path():
    """Talk with whisper:small not downloaded says "Run freefall speech-model
    install whisper:small", but an installed copy had no `freefall` command:
    freefall-brain.cmd only serves, and the launcher takes no arguments."""
    from freefall.audio import local_speech

    assert "freefall speech-model install" in Path(local_speech.__file__).read_text(encoding="utf-8")
    shim = (PKG / "bin" / "freefall.cmd").read_text(encoding="utf-8")
    assert shim.isascii()
    # The bundled Python, one folder up, isolated, with every argument.
    assert shim.splitlines()[-1] == '"%~dp0..\\brain\\python\\python.exe" -I -B -m freefall.cli %*'
    assert 'cmd.exe /d /c "freefall speech-model install --help"' in CHECK


@pytest.mark.skipif(sys.platform != "win32", reason="runs cmd.exe")
def test_the_command_runs_speech_model_and_doctor_and_refuses_the_rest(tmp_path):
    """Tasks start from the Start menu; this name runs only the two commands."""
    bin_dir = tmp_path / "Free fall (x86) & co" / "bin"
    bin_dir.mkdir(parents=True)
    text = (PKG / "bin" / "freefall.cmd").read_text(encoding="ascii")
    python = '"%~dp0..\\brain\\python\\python.exe"'
    assert text.count(python) == 1
    shim = text.replace(python, f'"{sys.executable}"').replace("-m freefall.cli", '"%~dp0args.py"')
    (bin_dir / "freefall.cmd").write_text(shim, encoding="ascii")
    (bin_dir / "args.py").write_text("import sys\nprint(sys.argv[1:])\nsys.exit(3)\n", encoding="ascii")

    def run(*args):
        done = subprocess.run(
            ["cmd.exe", "/d", "/c", "call", str(bin_dir / "freefall.cmd"), *args],
            capture_output=True,
            text=True,
            timeout=60,
            stdin=subprocess.DEVNULL,
        )
        return done.returncode, done.stdout.strip()

    install = ("speech-model", "install", "whisper:small")
    assert run(*install) == (3, str(list(install)))
    assert run("doctor", "--help") == (3, "['doctor', '--help']")
    for args in (("run", "--live", "--yes-live"), ("mcp",), ("update",), ("serve",), ("--help",), ("",), ()):
        code, out = run(*args)
        assert code == 2 and "freefall speech-model install whisper:small" in out and "[" not in out, (args, out)


def test_freefall_brain_cmd_works_by_name_from_path():
    """Public #1105: in a new CMD window, `freefall-brain.cmd` was "not
    recognized". The installer puts only bin\\ on PATH, and the brain launcher
    sits one folder up. bin\\freefall-brain.cmd runs it, and the install check
    finds both commands on the new PATH and starts the brain by name."""
    envs = [e for e in wxs().iter(f"{W}Environment") if e.get("Name") == "PATH"]
    assert [e.get("Value") for e in envs] == ["[INSTALLFOLDER]bin"], "PATH gets bin\\ and nothing else"
    # The machine PATH, taken away on uninstall (public #1131).
    assert envs[0].get("System") == "yes" and envs[0].get("Permanent") == "no"
    shim = (PKG / "bin" / "freefall-brain.cmd").read_text(encoding="utf-8")
    assert shim.isascii()
    code = [ln.strip() for ln in shim.splitlines() if ln.strip() and not ln.strip().lower().startswith("rem")]
    # The real launcher, one folder up, with every argument (--port and the like).
    assert code[0] == "@echo off" and '"%HERE%..\\freefall-brain.cmd" %*' in code and 'set "HERE=%~dp0"' in code
    brain = (PKG / "freefall-brain.cmd").read_text(encoding="utf-8")
    assert '"%~dp0brain\\python\\python.exe" -I -B -m' in brain, (
        "resolves from its own folder, wherever it is called from"
    )
    for needle in (
        '"bin\\freefall-brain.cmd"',
        '[Environment]::GetEnvironmentVariable("Path", "Machine")',
        "& where.exe $Name",
        '@("freefall-brain.cmd", "freefall.cmd", "freefall-windows.exe")',
        'cmd.exe /d /c "freefall-brain.cmd --help"',
        "$env:Path = $OldPath",
        # Public #1131: bin\ is on the machine PATH and gone after uninstall;
        # by name, from a folder with no launcher, the installed copy answers.
        "machine PATH is missing $BinDir",
        "machine PATH still has $BinDir after uninstall",
        "Push-Location -LiteralPath $env:TEMP",
        "Pop-Location",
        "$Want = Join-Path $BinDir $Name",
    ):
        assert needle in CHECK, needle


def test_start_menu_arguments_stop_before_any_probe():
    # The menu entry must never silently start an interactive task with a
    # different provider when someone pastes the Python CLI example (#2555).
    assert START.index('if not "%~1"=="" goto unsupported_args') < START.index('if not exist "%CLIENT%"')
    usage = START.split("\n:unsupported_args\n", 1)[1].split("exit /b 2", 1)
    assert len(usage) == 2
    assert "freefall-brain.cmd" in usage[0] and "--provider fake:demo --decider local" in usage[0]
    assert "freefall-windows.exe" in usage[0] and "--fake --mode dry-run --text hi" in usage[0]
    assert "%" not in usage[0] and "pause" not in usage[0]


def test_the_launcher_starts_the_brain_once_and_runs_tasks_in_dry_run():
    assert START.isascii()
    lines = [ln.strip() for ln in START.splitlines() if not ln.strip().lower().startswith(("rem", "echo"))]
    body = "\n".join(lines)
    # Start the brain only when no brain answers the connection check. The
    # check runs on fake backends: no input hooks, no screen frame, and no
    # sharing notice the user would never see (output goes to nul). Only exit
    # 0 is ready and only 1 starts a brain; any other code, negative ones
    # included, stops (see the cmd.exe run below).
    assert '"%CLIENT%" --fake >nul 2>&1\nset "CODE=%errorlevel%"\nif "%CODE%"=="0" goto ready' in body
    assert 'if not "%CODE%"=="1" goto client_failed' in body
    assert "if not errorlevel 1 goto ready" not in body, "a negative code is not ready"
    assert '"%CLIENT%" --fake --brain "%BRAIN_URL%" >nul 2>&1 && goto ready' in body
    probes = re.findall(r'"%CLIENT%"[^\n]*>nul', body)
    assert len(probes) == 2 and all("--fake" in p for p in probes), probes
    # Says plainly, before anything, that the Windows preview does not act yet.
    notice = START.index("It does not click or type yet.")
    assert notice < START.index('"%CLIENT%"') and "plans each task and shows what it would do" in START
    assert 'start "Freefall brain" /min "%HERE%freefall-brain.cmd" --only-named-hosted' in body
    # A typed task stays text: delayed expansion, quotes dropped, one argument.
    assert "setlocal EnableDelayedExpansion" in body and 'set "TASK=!TASK:"=!"' in body
    assert '"!CLIENT!" --seconds 180 --brain "!BRAIN_URL!" --text "!TASK!"' in body
    assert "--mode" not in body, "the Start menu entry runs in the client's default mode, dry-run"


_FAKE_CLIENT = r"""@echo off
setlocal
set /a n=0
if exist "%~dp0count.txt" set /p n=<"%~dp0count.txt"
set /a n+=1
>"%~dp0count.txt" echo %n%
set "c="
if exist "%~dp0code%n%.txt" set /p c=<"%~dp0code%n%.txt"
if not defined c set /p c=<"%~dp0default.txt"
exit /b %c%
"""


@pytest.mark.skipif(sys.platform != "win32", reason="runs the launcher in cmd.exe")
def test_the_launcher_stops_when_the_client_fails_and_never_says_ready(tmp_path):
    """A missing client, exit 2 or a negative code (Windows could not load or
    stopped it) used to start the brain and print ready, or wait out every
    probe; a missing brain file did too. The launcher runs in cmd.exe from a
    folder with spaces, parentheses and &, with a .cmd stand-in for the client
    (called with call) that exits with the codes given, and the brain start
    and task prompt replaced, so nothing waits, opens or listens."""
    script = START.replace(r"bin\freefall-windows.exe", r"bin\freefall-windows.cmd")
    script = script.replace('"%CLIENT%" --fake', 'call "%CLIENT%" --fake')
    script = script.replace('start "Freefall brain" /min "%HERE%', 'call "%HERE%')
    script = script.replace('set /p "TASK=What should Freefall do? "', "echo TASK-PROMPT& exit /b 0")
    # The owner token comes from the bundled Python; the stand-in prints a fixed one.
    token_call = 'call "%MISSING%" -I -B -c "import secrets; print(secrets.token_hex(32))"'
    assert token_call in script
    script = script.replace(token_call, "echo 0000000000000000000000000000000000000000000000000000000000000000")
    assert script.count('call "%CLIENT%" --fake') == 2 and "TASK-PROMPT" in script and 'start "' not in script

    def run(codes, default=0, *, client=True, brain=True, python=True, env=None, port=8765, task=False, args=()):
        here = tmp_path / f"case {len(list(tmp_path.iterdir()))}" / "Free fall (x86) & co"
        (here / "bin").mkdir(parents=True)
        port_call = 'call "%MISSING%" -I -B -m freefall.windows_port'
        assert port_call in script
        launcher = script.replace(port_call, f"echo {port}")
        if task:
            launcher = launcher.replace("echo TASK-PROMPT& exit /b 0", 'set "TASK=preview"')
            launcher = launcher.replace('"!CLIENT!" ', 'call "!CLIENT!" ')
            launcher = launcher.replace("\ngoto ask", "\nexit /b 0")
        (here / "freefall.cmd").write_text(launcher, encoding="ascii")
        if client:
            (here / "bin/freefall-windows.cmd").write_text(_FAKE_CLIENT, encoding="ascii")
        for i, code in enumerate(codes, 1):
            (here / f"bin/code{i}.txt").write_text(f"{code}\n", encoding="ascii")
        (here / "bin/default.txt").write_text(f"{default}\n", encoding="ascii")
        if brain:
            # The brain records the owner token it was started with.
            brain_cmd = '@echo off\n>"%~dp0started.txt" echo %FREEFALL_OWNER_TOKEN% %FREEFALL_OWNER_BRAIN% %*\n'
            (here / "freefall-brain.cmd").write_text(brain_cmd, encoding="ascii")
        if python:
            (here / "brain/python").mkdir(parents=True)
            (here / "brain/python/python.exe").write_bytes(b"MZ")
        # stdin from nul: timeout and pause return at once.
        done = subprocess.run(
            ["cmd.exe", "/d", "/c", "call", str(here / "freefall.cmd"), *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=120,
            env=None if env is None else {**os.environ, **env},
        )
        count = here / "bin/count.txt"
        probes = int(count.read_text().strip()) if count.exists() else 0
        started = here / "started.txt"
        if started.exists():
            assert started.read_text().split() == [
                "0" * 64,
                f"ws://127.0.0.1:{port}/v1/session",
                "--only-named-hosted",
                "--port",
                str(port),
            ]
        return done.returncode, done.stdout, probes, started.exists()

    for args in (
        ["run", "--provider", "fake:demo", "--decider", "local", "--text", "private words"],
        ["doctor"],
        ["--help"],
        [""],
    ):
        code, out, probes, started = run([0], args=args)
        assert code == 2 and probes == 0 and not started
        assert "freefall-brain.cmd" in out and "freefall-windows.exe" in out
        assert "TASK-PROMPT" not in out and "private words" not in out

    def stopped(result, *named):
        code, out, _, started = result
        assert code == 1 and "Freefall is ready" not in out and "TASK-PROMPT" not in out and not started, out
        for text in named:
            assert text in out, (text, out)

    client = "Free fall (x86) & co\\bin\\freefall-windows.cmd"
    stopped(run([], client=False), "client is missing", client)
    stopped(run([2]), "code 2:", client)
    stopped(run([1], port="busy"), "8765 through 8775")
    code, out, probes, started = run([1, 0], port=8767, env={"BRAIN_PORT": "8765"})
    assert code == 0 and "Using port 8767" in out and started and probes == 2
    # #1826: Windows can block the executable before it can print an error.
    blocked = 1073751882
    stopped(run([blocked]), "1073751882", client, "Smart App Control", "CodeIntegrity", "3077")
    for first, task in ((1, False), (0, True)):
        code, out, probes, started = run([first, blocked], task=task)
        assert code == 1 and probes == 2 and started == (first == 1), out
        assert "Smart App Control" in out and "reinstall" not in out.lower(), out
    for other in (blocked - 1, blocked + 1):
        result = run([other])
        stopped(result, f"code {other}:", client)
        assert "Smart App Control" not in result[1]
    stopped(run([-1073741515]), "code -1073741515:", client)
    # Another Freefall's brain answers and serves only its own Freefall (exit 3):
    # say so at once instead of starting a brain that cannot get the port.
    stopped(run([3]), "Freefall is already running", '"Freefall brain" window')
    # An ERRORLEVEL variable in the environment must not stand in for the code.
    stopped(run([2], env={"ERRORLEVEL": "0"}), "code 2:", client)
    # A token left in the environment is cleared: only the fresh one reaches the brain.
    code, _, _, started = run([1, 0], env={"FREEFALL_OWNER_TOKEN": "stale" * 8})
    assert code == 0 and started
    stopped(run([1], brain=False), "Free fall (x86) & co\\freefall-brain.cmd")
    stopped(run([1], python=False), "Free fall (x86) & co\\brain\\python\\python.exe")
    # Freefall opened twice at once: the port was free when looked for, then
    # the other launcher's brain got it first and answers 3 while this one
    # waits. Say so at once, not after 61 probes.
    code, out, probes, started = run([1, 1], default=3)
    assert code == 1 and probes == 3 and started and "Freefall is already running" in out, out
    assert "within a minute" not in out and "Freefall is ready" not in out and "TASK-PROMPT" not in out, out
    # Unchanged: a brain that answers is reused without its files; one that
    # starts is waited for, through a crash on a retry; 61 probes then stop.
    code, out, probes, started = run([0], brain=False, python=False)
    assert code == 0 and "Freefall is ready" in out and "TASK-PROMPT" in out and probes == 1 and not started
    code, out, probes, started = run([1, -1073741819])
    assert code == 0 and "Freefall is ready" in out and probes == 3 and started
    code, out, probes, started = run([], default=1)
    assert code == 1 and "within a minute" in out and "Freefall is ready" not in out and probes == 61 and started


def test_the_launcher_waits_longer_than_the_brain_lets_a_task_run():
    # The client gives up on a task after 30 s unless told otherwise, while the
    # brain lets a task run for max_seconds. A Start menu task must end on the
    # brain's limit, with its message, not on the client's shorter default.
    from freefall.config import Config

    tasks = re.findall(r'"!CLIENT!"([^\n]*)--text "!TASK!"', START)
    assert len(tasks) == 1, tasks
    seconds = re.fullmatch(r' --seconds (\d+) --brain "!BRAIN_URL!" ', tasks[0])
    assert seconds, tasks[0]
    assert int(seconds.group(1)) > Config().max_seconds


def test_the_launcher_looks_for_a_port_only_when_no_brain_answers():
    # Probe first: a brain that answers is used and no port is looked for
    # (the cmd.exe runs above). Only after that, and after the owner token,
    # does the bundled Python look for a port from 8765 through 8775; the
    # single-port check that stopped at once when 8765 was held is gone.
    finder = 'call "%MISSING%" -I -B -m freefall.windows_port'
    assert START.count(finder) == 1
    assert "8765); exec(" not in START and ":port_taken" not in START
    first = START.index('"%CLIENT%" --fake >nul 2>&1\nset "CODE=%errorlevel%"')
    assert first < START.index("secrets.token_hex") < START.index(finder) < START.index('start "Freefall brain"')
    assert "netsh interface ipv4 show excludedportrange protocol=tcp" in START


def test_start_menu_skips_occupied_ports_and_releases_the_probe():
    import socket

    from freefall.windows_port import launcher_port

    with socket.socket() as busy, socket.socket() as spare:
        busy.bind(("127.0.0.1", 0))
        busy.listen()
        occupied = busy.getsockname()[1]
        spare.bind(("127.0.0.1", 0))
        free = spare.getsockname()[1]
        spare.close()
        assert launcher_port([occupied]) is None
        assert launcher_port([occupied, free]) == free
        # Windows can keep all of 8765 to 8775: any free port is next.
        any_free = launcher_port([occupied, 0])
        assert any_free not in (None, 0, occupied)
        with socket.socket() as brain:
            brain.bind(("127.0.0.1", free))


@pytest.mark.skipif(sys.platform != "win32", reason="Windows socket rules")
def test_the_port_finder_binds_as_the_brain_does():
    from freefall.windows_port import launcher_port

    # A program on 0.0.0.0 only: the brain can still bind 127.0.0.1 there.
    with socket.socket() as wide:
        wide.bind(("0.0.0.0", 0))
        wide.listen(16)
        port = wide.getsockname()[1]
        assert launcher_port([port]) == port
    # One that holds 0.0.0.0 exclusively: binding 127.0.0.1 there is refused
    # (WSAEACCES) for the brain as well, so the port is skipped.
    with socket.socket() as sole:
        sole.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        sole.bind(("0.0.0.0", 0))
        sole.listen(16)
        assert launcher_port([sole.getsockname()[1]]) is None


def test_the_install_never_turns_start_at_sign_in_on_and_uninstall_takes_it_away():
    pkg = wxs().find(f"{W}Package")
    # Nothing in the package writes the user's Run key: the tray's menu item
    # does, when that user turns "Start when I sign in" on.
    assert "CurrentVersion\\Run" not in WXS_TEXT
    assert 'pub const RUN_KEY: &str = "Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Run";' in TRAY_RS
    (ca,) = [c for c in pkg.findall(f"{W}CustomAction") if c.get("Id") == "ForgetSignIn"]
    assert ca.get("ExeCommand") == '"[INSTALLFOLDER]bin\\freefall-tray.exe" --forget-sign-in'
    assert 'pub const FORGET_SIGN_IN: &str = "--forget-sign-in";' in TRAY_RS
    # As the uninstalling user (their HKCU), not as SYSTEM, before the files
    # go; a failure there does not stop the uninstall.
    assert (ca.get("Execute"), ca.get("Impersonate"), ca.get("Return")) == ("deferred", "yes", "ignore")
    (step,) = pkg.find(f"{W}InstallExecuteSequence").findall(f"{W}Custom")
    assert (step.get("Action"), step.get("Before")) == ("ForgetSignIn", "RemoveFiles")
    # A full uninstall only: an upgrade keeps the user's choice.
    assert step.get("Condition") == 'REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE'
    # The CI and release msi jobs check both on a real install.
    assert 'pub const RUN_VALUE: &str = "Freefall tray";' in TRAY_RS
    assert 'pub const AT_SIGN_IN: &str = "--at-sign-in";' in TRAY_RS
    for needle in (
        '$RunValue = "Freefall tray"',
        '"`"$TrayExe`" --at-sign-in"',
        "the install wrote a sign-in entry",
        "the sign-in entry is still there after uninstall",
    ):
        assert needle in CHECK, needle


def test_the_install_check_follows_the_trays_start_menu_entry():
    # The WiX "Freefall (tray)" shortcut (see test_a_start_menu_entry_runs_the_launcher):
    # the install check finds it, follows it to the installed tray and sees it go.
    assert 'Start Menu\\Programs\\Freefall (tray).lnk"' in CHECK
    for needle in (
        '"bin\\freefall-tray.exe"',
        '$TrayExe = Join-Path $BinDir "freefall-tray.exe"',
        "if ($TrayLink.TargetPath -ne $TrayExe)",
        "the tray's Start menu entry is still there after uninstall",
    ):
        assert needle in CHECK, needle
    assert CHECK.index("$TrayExe = Join-Path") < CHECK.index("$TrayLink") < CHECK.index("New-ItemProperty")


def test_the_install_check_starts_the_tray_and_quits_it():
    # The install check posts the tray menu's Quit to the tray's own windows,
    # by the names and id the tray uses.
    tray = (ROOT / "clients/windows/src/bin/tray.rs").read_text(encoding="utf-8")
    assert "const ID_QUIT: usize = 4;" in tray and "$TrayIdQuit = 4" in CHECK
    # It waits for the status line the tray sets once the brain started
    # (Ready) or failed (No brain, which fails the check), read with a
    # bounded WM_GETTEXT, and both windows must be the started process's.
    assert "const ID_STATUS: usize = 5;" in tray and "$TrayIdStatus = 5" in CHECK
    assert 'set_status(app, "Ready. Esc twice stops a task.")' in tray
    assert 'set_status(app, "No brain: see the log, fix Settings, then Save.")' in tray
    assert "GetWindowTextW" not in CHECK
    assert "SendMessageTimeoutW($Control, 0x000D, [IntPtr]256, $Text, 0x0002, $TimeoutMs, [ref]$Result)" in CHECK
    assert 'if (-not $Status.StartsWith("Ready"))' in CHECK
    # Both waits run on one monotonic deadline each, capped sleeps and
    # reads, and end when the tray exits.
    assert "[System.Diagnostics.Stopwatch]::StartNew()" in CHECK and "$Watch.Restart()" in CHECK
    assert "$LeftMs = 30000 - $Watch.ElapsedMilliseconds" in CHECK
    assert CHECK.count("$LeftMs = 90000 - $Watch.ElapsedMilliseconds") == 2
    assert "Get-ControlText $StatusControl ([Math]::Min(1000, $LeftMs))" in CHECK
    assert CHECK.count("Start-Sleep -Milliseconds ([Math]::Min(500, $LeftMs))") == 2
    assert CHECK.count("if ($Tray.HasExited)") == 2
    assert "for ($i = 0; $i -lt 180" not in CHECK
    # Ready must come with the tray's own brain, the install folder's python
    # as its child, and Quit must end that brain too.
    assert '$BrainExe = Join-Path $InstallDir "brain\\python\\python.exe"' in CHECK
    assert 'Get-CimInstance Win32_Process -Filter "ParentProcessId = $($Tray.Id)"' in CHECK
    assert "if ($Brains.Count -ne 1)" in CHECK
    assert CHECK.index("$Brain = Get-Process") < CHECK.index("PostMessageW($TrayWindow")
    assert "if (-not $Brain.WaitForExit(15000))" in CHECK
    # The brain the tray starts is given the saved push-to-talk
    # speech-to-text, as the tray's Settings save it.
    assert (
        'pub fn stt_path(app_data: &Path) -> PathBuf {\n    app_data.join("Freefall").join("tray-stt.txt")' in TRAY_RS
    )
    assert '$TraySttFile = Join-Path $env:APPDATA "Freefall\\tray-stt.txt"' in CHECK
    assert '[System.IO.File]::WriteAllText($TraySttFile, "off")' in CHECK
    assert "if ($BrainLine -notmatch '\\s--stt off(\\s|$)')" in CHECK
    assert CHECK.index("WriteAllText($TraySttFile") < CHECK.index("Start-Process -FilePath $TrayLink.TargetPath")
    assert "Remove-Item -LiteralPath $TraySttFile" in CHECK
    assert CHECK.count("-ne $Tray.Id)") == 2
    assert "if (-not [FreefallCheck.User32]::PostMessageW(" in CHECK
    assert 'lpszClassName: w!("FreefallTray")' in tray
    assert 'w!("Freefall task")' in tray and 'w!("Freefall tray")' in tray
    for needle in (
        'FindWindowW("FreefallTray", "Freefall task")',
        'FindWindowExW([IntPtr](-3), [IntPtr]::Zero, "FreefallTray", "Freefall tray")',
        "PostMessageW($TrayWindow, 0x0111, [IntPtr]$TrayIdQuit, [IntPtr]::Zero))",
        "if (-not $Tray.WaitForExit(30000))",
        "still running from $InstallDir after the tray closed",
    ):
        assert needle in CHECK, needle
    # The tray starts from its Start menu entry's target, before the
    # uninstall, which cannot remove files that are still running.
    assert CHECK.index("$TrayLink = ") < CHECK.index("Start-Process -FilePath $TrayLink.TargetPath")
    assert CHECK.index("Start-Process -FilePath $TrayLink.TargetPath") < CHECK.index('Write-Host "uninstall"')


def test_ci_and_release_install_check_and_remove_the_msi():
    for name, text in WORKFLOWS.items():
        job = re.search(r"(?ms)^  msi:\n(.*?)(?=^  [\w-]+:\n|\Z)", text).group(1)
        assert job.index("build-msi.ps1") < job.index("check-msi.ps1"), name
    for needle in (
        'DisplayName -ceq "Freefall"',
        "Start Menu\\Programs\\Freefall.lnk",
        'Join-Path $InstallDir "freefall.cmd"',
        "/qn",
        "/l*v",
        "-notin @(0, 3010, 1641)",
        "still lists Freefall after uninstall",
        "is still there after uninstall",
        "import freefall.cli, pywintypes, win32api, win32con, win32job, mcp.os.win32.utilities",
    ):
        assert needle in CHECK, needle


def test_only_what_the_brain_runs_is_shipped():
    for name in ('"setuptools"', '"_distutils_hack"', '"distutils-precedence.pth"', '"pythonwin"', '"win32comext"'):
        assert name in SCRIPT, name
    assert '$Win32Keep = @("win32api.pyd", "win32job.pyd", "_win32sysloader.pyd")' in SCRIPT
    # The build proves the pruned pywin32 still loads what mcp imports.
    assert "import pywintypes, win32api, win32con, win32job, mcp.os.win32.utilities" in SCRIPT
    prune = SCRIPT.index("$Win32Keep")
    assert prune < SCRIPT.index("import pywintypes, win32api") and prune < SCRIPT.index("-m compileall")


def test_mcp_needs_no_more_of_pywin32_than_is_kept():
    import mcp

    utilities = Path(mcp.__file__).parent / "os" / "win32" / "utilities.py"
    imported = set(re.findall(r"^\s*import (\w+)", utilities.read_text(encoding="utf-8"), re.M))
    pywin32 = {m for m in imported if m.startswith(("win32", "pywin", "pythoncom"))}
    assert pywin32 == {"pywintypes", "win32api", "win32con", "win32job"}


def test_the_lock_tool_reads_and_writes_utf8():
    # The Windows build runs check-lock and check-report, where the default
    # encoding is the ANSI code page.
    tool = (ROOT / "scripts/dmg_brain.py").read_text(encoding="utf-8")
    calls = re.findall(r"\.(?:read|write)_text\((.*)", tool)
    assert len(calls) >= 8
    for call in calls:
        assert 'encoding="utf-8"' in call, call
