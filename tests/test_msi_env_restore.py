"""The MSI build clears PIP_* for pip, then gives the caller's settings back."""

import hashlib
import os
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

import pytest

SCRIPT = Path("clients/windows/packaging/build-msi.ps1")
CALLER = {"PIP_INDEX_URL": "https://example.invalid/simple", "PIP_NO_INPUT": "0", "PIP_TIMEOUT": "7"}

# Steps 1 and 2 run on stubs: no cargo, download, signature check or pip.
# The script then stops at the first check after step 3's pip block.
COMMAND = r"""
$ErrorActionPreference = 'Stop'
function Get-Pip { $p = @{}; Get-ChildItem env: | Where-Object { $_.Name -like 'PIP_*' } | ForEach-Object { $p[$_.Name] = $_.Value }; $p }
function Format-Pip($p) { ($p.Keys | Sort-Object | ForEach-Object { "$_=$($p[$_])" }) -join ';' }
$before = Format-Pip (Get-Pip)
function cargo {
    $global:LASTEXITCODE = 0
    foreach ($name in @('freefall-windows', 'freefall-tray')) {
        $exe = Join-Path (Get-Location) "clients\target\release\$name.exe"
        @{ reason = 'compiler-artifact'; target = @{ name = $name }; executable = $exe } |
            ConvertTo-Json -Compress
    }
}
function Invoke-WebRequest { param($Uri, $OutFile, [switch] $UseBasicParsing) Copy-Item -LiteralPath $env:FIXTURE_ZIP -Destination $OutFile }
function Get-AuthenticodeSignature {
    param($LiteralPath)
    $cert = [pscustomobject] @{ Thumbprint = 'BC3C0F36FC89EE2CAB2F6A91C724C8C0DB625032' }
    $cert | Add-Member ScriptMethod GetNameInfo { 'Python Software Foundation' }
    [pscustomobject] @{ Status = 'Valid'; SignerCertificate = $cert }
}
function StubPython {
    $line = "$args"
    $global:LASTEXITCODE = 0
    if ($line -like '*-c *') { return '3.13' }
    if ($line -like '*check-lock*') {
        $global:during = Format-Pip (Get-Pip)
        if ($env:STEP_OUTCOME -eq 'failure') { $global:LASTEXITCODE = 1 }
    }
    if ($line -like '*-m venv*') { New-Item -ItemType Directory -Force -Path $args[-1] | Out-Null }
}
function StubPip {
    if ($env:STEP_OUTCOME -eq 'throw') { throw 'cannot start pip' }
    $global:LASTEXITCODE = 0
}
$venvPython = Join-Path (Get-Location) 'clients\windows\packaging\out\build-venv\Scripts\python.exe'
Set-Alias -Name $venvPython -Value StubPip -Scope Global
$expected = @{
    success = "pywin32's win32\win32api.pyd is missing: its layout changed"
    failure = 'scripts\brain-lock-windows.txt does not match pyproject.toml'
    throw = 'cannot start pip'
}
try {
    & .\clients\windows\packaging\build-msi.ps1 -HostPython StubPython -PythonSha256 $env:FIXTURE_SHA
} catch {
    if ($_.Exception.Message -ne $expected[$env:STEP_OUTCOME]) { throw }
    if ($during -cne 'PIP_CONFIG_FILE=nul;PIP_NO_INPUT=1') { throw "pip ran with $during" }
    $after = Format-Pip (Get-Pip)
    if ($after -cne $before) { throw "PIP_* was '$before' and is now '$after'" }
    exit 0
}
exit 1
"""


def _fixture_zip(path: Path) -> str:
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("python.exe", b"fixture")
        for i in range(10):
            z.writestr(f"_mod{i}.pyd", b"fixture")
        z.writestr("python313._pth", "python313.zip\n.\n")
    return hashlib.sha256(path.read_bytes()).hexdigest()


@pytest.mark.skipif(sys.platform != "win32", reason="needs Windows PowerShell")
@pytest.mark.parametrize("caller", [CALLER, {}], ids=["caller-settings", "no-caller-settings"])
@pytest.mark.parametrize("outcome", ["success", "failure", "throw"])
def test_msi_build_gives_back_the_callers_pip_settings(tmp_path, caller, outcome):
    script = tmp_path / SCRIPT
    script.parent.mkdir(parents=True)
    root = Path(__file__).resolve().parents[1]
    shutil.copyfile(root / SCRIPT, script)
    client = tmp_path / "clients/target/release/freefall-windows.exe"
    client.parent.mkdir(parents=True)
    client.write_bytes(b"fixture")
    client.with_name("freefall-tray.exe").write_bytes(b"fixture")
    archive = tmp_path / "fixture-embed.zip"
    # A parent PowerShell 7 leaves its own module path in the environment, where
    # Windows PowerShell finds no Get-FileHash. Without the name it sets its own.
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("PIP_", "PSMODULEPATH"))}
    env.update(caller, STEP_OUTCOME=outcome, FIXTURE_ZIP=str(archive), FIXTURE_SHA=_fixture_zip(archive))

    subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", COMMAND],
        cwd=tmp_path,
        env=env,
        timeout=60,
        check=True,
    )
