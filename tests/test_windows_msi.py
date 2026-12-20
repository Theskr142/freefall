"""Run the MSI staging step with Cargo and the download stubbed out."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
from test_check_msi import pe

pytestmark = pytest.mark.skipif(sys.platform != "win32", reason="Windows MSI build script")
REPO = Path(__file__).resolve().parents[1]
SCRIPT = Path("clients/windows/packaging/build-msi.ps1")
# build-msi.ps1 runs this on both binaries it staged, so the fake checkout needs it.
CHECK_MSI = Path("scripts/ci/check_msi.py")
CLIENT = pe(["KERNEL32.dll"])  # a client the import check passes


def checkout(root: Path) -> Path:
    script = root / SCRIPT
    script.parent.mkdir(parents=True)
    shutil.copyfile(REPO / SCRIPT, script)
    (root / CHECK_MSI).parent.mkdir(parents=True)
    shutil.copyfile(REPO / CHECK_MSI, root / CHECK_MSI)
    return script.parent / "out/stage/bin/freefall-windows.exe"


@pytest.mark.parametrize(
    "target, error",
    [
        ("clients/target", None),
        ("short path", None),
        ("short [path]", None),
        (None, "did not report"),
        ("failed", "cargo build failed"),
        ("runtime", "freefall-windows.exe needs a Visual C++ runtime DLL"),
        ("tray-runtime", "freefall-tray.exe needs a Visual C++ runtime DLL"),
        ("missing-tray", "did not report exactly one freefall-tray executable"),
        ("duplicate-tray", "did not report exactly one freefall-tray executable"),
    ],
)
def test_msi_stages_only_the_reported_binaries(tmp_path, target, error):
    staged = checkout(tmp_path)
    default = tmp_path / "clients/target/release/freefall-windows.exe"
    default.parent.mkdir(parents=True)
    if target != "short path":
        # A stale client where the build used to be, which the import check would pass.
        default.write_bytes(CLIENT)
        default.with_name("freefall-tray.exe").write_bytes(CLIENT)
    messages = [{"reason": "compiler-artifact", "target": {"name": "other"}, "executable": str(default)}]
    if target:
        client = tmp_path / target / "release/freefall-windows.exe"
        client.parent.mkdir(parents=True, exist_ok=True)
        # The import check runs on the client this build reported, not the stale one.
        current = pe(["KERNEL32.dll", "VCRUNTIME140.dll"]) if target == "runtime" else CLIENT + b"current"
        client.write_bytes(current)
        messages.append(
            {"reason": "compiler-artifact", "target": {"name": "freefall-windows"}, "executable": str(client)}
        )
    tray = tmp_path / (target or "elsewhere") / "release/freefall-tray.exe"
    tray.parent.mkdir(parents=True, exist_ok=True)
    tray_bytes = pe(["VCRUNTIME140.dll"]) if target == "tray-runtime" else CLIENT + b"tray"
    tray.write_bytes(tray_bytes)
    if target != "missing-tray":
        artifact = {"reason": "compiler-artifact", "target": {"name": "freefall-tray"}, "executable": str(tray)}
        messages.extend([artifact] * (2 if target == "duplicate-tray" else 1))
    messages.append({"reason": "build-finished", "success": target != "failed"})
    (tmp_path / "cargo.jsonl").write_text("\n".join(map(json.dumps, messages)), encoding="utf-8")

    # Stop before the first download. No toolchain, installer or network access.
    command = r"""
    function cargo {
        $global:LASTEXITCODE = if (Test-Path failed) { 1 } else { 0 }
        if ($args -contains '--message-format=json-render-diagnostics') { Get-Content cargo.jsonl }
    }
    function Invoke-WebRequest { throw 'reached download' }
    try {
        & .\clients\windows\packaging\build-msi.ps1 -PythonSha256 ('0' * 64)
    } catch {
        Write-Output $_.Exception.Message
    }
    """
    result = subprocess.run(
        [shutil.which("pwsh") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=30,
        check=True,
    )
    if error:
        assert error in result.stdout
        assert "reached download" not in result.stdout
        if target not in ("runtime", "tray-runtime"):
            assert not staged.exists()
            assert not staged.with_name("freefall-tray.exe").exists()
    else:
        assert "reached download" in result.stdout
        assert staged.read_bytes() == current
        assert staged.with_name("freefall-tray.exe").read_bytes() == tray_bytes


@pytest.mark.parametrize(
    "encoding, outcome",
    [
        (437, "success"),
        (1252, "success"),
        (65001, "success"),
        (437, "failure"),
        (1252, "failure"),
        (65001, "failure"),
        (437, "duplicate"),
    ],
)
def test_msi_decodes_native_cargo_json_and_restores_encoding(tmp_path, encoding, outcome):
    staged = checkout(tmp_path)
    client = tmp_path / "caf\u00e9 [\u4e2d\u6587]" / "release/freefall-windows.exe"
    client.parent.mkdir(parents=True)
    client.write_bytes(CLIENT)

    # A native process must emit the UTF-8 bytes. A PowerShell function
    # returning strings would skip the decoding that broke these paths.
    artifact = {"reason": "compiler-artifact", "target": {"name": "freefall-windows"}, "executable": str(client)}
    messages = [artifact] * (2 if outcome == "duplicate" else 1)
    tray = client.with_name("freefall-tray.exe")
    tray.write_bytes(CLIENT + b"tray")
    messages.append({"reason": "compiler-artifact", "target": {"name": "freefall-tray"}, "executable": str(tray)})
    messages.append({"reason": "build-finished", "success": outcome != "failure"})
    (tmp_path / "cargo.jsonl").write_text(
        "\n".join(json.dumps(m, ensure_ascii=False) for m in messages), encoding="utf-8"
    )
    (tmp_path / "cargo.cmd").write_bytes(b"@echo off\r\ntype cargo.jsonl\r\nexit /b %CARGO_EXIT%\r\n")

    command = r"""
    $ErrorActionPreference = 'Stop'
    $env:PATH = (Get-Location).Path + ';' + $env:PATH
    function Invoke-WebRequest { throw 'reached download' }
    $original = [Console]::OutputEncoding
    try {
        $page = [int]$env:CALLER_PAGE
        [Console]::OutputEncoding = [Text.Encoding]::GetEncoding($page)
        try {
            & .\clients\windows\packaging\build-msi.ps1
        } catch {
            Write-Output $_.Exception.Message
        }
        if ([Console]::OutputEncoding.CodePage -ne $page) { throw 'caller encoding changed' }
    } finally {
        [Console]::OutputEncoding = $original
    }
    """
    result = subprocess.run(
        [shutil.which("pwsh") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=tmp_path,
        env={**os.environ, "CALLER_PAGE": str(encoding), "CARGO_EXIT": "1" if outcome == "failure" else "0"},
        capture_output=True,
        timeout=30,
        check=True,
    )
    if outcome == "success":
        assert b"reached download" in result.stdout
        assert staged.read_bytes() == CLIENT
        assert staged.with_name("freefall-tray.exe").read_bytes() == CLIENT + b"tray"
    else:
        assert (b"cargo build failed" if outcome == "failure" else b"did not report exactly one") in result.stdout
        assert not staged.exists()
