<#
.SYNOPSIS
  Freefall from source on Windows: the Makefile's targets for a machine
  without make or bash.

.DESCRIPTION
  setup   venv in .venv (uv if present, else the Python launcher) and the brain
          installed editable with its test extras.
  build   cargo build of freefall-windows and the fixture app (debug, or
          -Release).
  brain   freefall serve on loopback, in this window (Ctrl+C stops it).
  run     freefall-windows against that brain; arguments after -- go to the
          client, e.g.  dev.ps1 run -- --private notepad --text "type hi"
  doctor  freefall doctor.
  test    the brain's Python tests and the Rust client tests.
  e2e     the desktop end-to-end tests (fixture app, capture, UI Automation,
          hooks), one process per test as CI does. They send Esc and Shift
          to the desktop: do not type while they run.

  Requires: Python 3.11+ (3.13 recommended), Rust via rustup, and the MSVC
  build tools (Visual Studio "Desktop development with C++").

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\windows\dev.ps1 setup
  powershell -ExecutionPolicy Bypass -File scripts\windows\dev.ps1 build
  powershell -ExecutionPolicy Bypass -File scripts\windows\dev.ps1 brain -Provider ollama:qwen3.5
  powershell -ExecutionPolicy Bypass -File scripts\windows\dev.ps1 run -- --text "open the File menu"
#>
# No param() block: everything after "--" goes to the client verbatim, and
# PowerShell would otherwise try to bind "--text" and the like as parameters
# of this script.
$Command = "setup"
$Port = 8765
# Planner as vendor:model; empty keeps the brain's own choice (config file
# or FREEFALL_PROVIDER).
$Provider = ""
$Release = $false
$ClientArgs = @()
$Commands = @("setup", "build", "brain", "run", "doctor", "test", "e2e")
for ($i = 0; $i -lt $args.Count; $i++) {
  $a = [string] $args[$i]
  if ($a -eq "--") { if ($i + 1 -lt $args.Count) { $ClientArgs = @($args[($i + 1)..($args.Count - 1)]) }; break }
  elseif ($a -eq "-Port") { $i++; $Port = [int] $args[$i] }
  elseif ($a -eq "-Provider") { $i++; $Provider = [string] $args[$i] }
  elseif ($a -eq "-Release") { $Release = $true }
  elseif ($Commands -contains $a) { $Command = $a }
  else { throw "Unknown argument '$a'. Usage: dev.ps1 <$($Commands -join '|')> [-Port N] [-Provider vendor:model] [-Release] [-- client arguments]" }
}

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..")).Path
$Venv = Join-Path $Root ".venv"
$Py = Join-Path $Venv "Scripts\python.exe"
$Clients = Join-Path $Root "clients"
$Profile_ = if ($Release) { "release" } else { "debug" }
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Clients "target" }
$Client = Join-Path $TargetDir "$Profile_\freefall-windows.exe"
$Brain = "ws://127.0.0.1:$Port/v1/session"
$CargoBin = Join-Path $HOME ".cargo\bin"
if ((Test-Path -LiteralPath $CargoBin) -and -not ($env:PATH -split ";" -contains $CargoBin)) {
  $env:PATH = "$CargoBin;$env:PATH"
}

function Invoke-Checked([string] $Exe, [string[]] $Arguments) {
  & $Exe @Arguments
  if ($LASTEXITCODE -ne 0) { throw "$Exe exited with $LASTEXITCODE" }
}

function Assert-Venv {
  if (-not (Test-Path -LiteralPath $Py)) { throw "No .venv yet: run 'dev.ps1 setup' first." }
}

function Assert-Cargo {
  if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo not found: install Rust from https://rustup.rs (and the MSVC build tools), then open a new terminal."
  }
}

switch ($Command) {
  "setup" {
    if (Get-Command uv -ErrorAction SilentlyContinue) {
      if (-not (Test-Path -LiteralPath $Py)) { Invoke-Checked uv @("venv", $Venv, "--python", "3.13") }
      Invoke-Checked uv @("pip", "install", "--python", $Py, "-e", "$Root[dev]")
    } else {
      if (-not (Test-Path -LiteralPath $Py)) {
        $launcher = Get-Command py -ErrorAction SilentlyContinue
        if ($launcher) { Invoke-Checked py @("-3", "-m", "venv", $Venv) } else { Invoke-Checked python @("-m", "venv", $Venv) }
      }
      Invoke-Checked $Py @("-m", "pip", "install", "-e", "$Root[dev]")
    }
    Invoke-Checked $Py @("-m", "freefall.cli", "--version")
    Write-Host "Brain installed in $Venv. Next: dev.ps1 build"
  }
  "build" {
    Assert-Cargo
    $cargoArgs = @("build", "--locked", "--manifest-path", (Join-Path $Clients "Cargo.toml"), "-p", "freefall-windows")
    if ($Release) { $cargoArgs += "--release" }
    Invoke-Checked cargo $cargoArgs
    Write-Host "Built $Client"
  }
  "brain" {
    Assert-Venv
    $serve = @("-m", "freefall.cli", "serve", "--port", "$Port", "--only-named-hosted")
    if ($Provider) { $serve += @("--provider", $Provider) }
    & $Py @serve
  }
  "run" {
    if (-not (Test-Path -LiteralPath $Client)) { throw "No client at ${Client}: run 'dev.ps1 build' first." }
    & $Client --brain $Brain @ClientArgs
    exit $LASTEXITCODE
  }
  "doctor" {
    Assert-Venv
    & $Py -m freefall.cli doctor
  }
  "test" {
    Assert-Venv
    Assert-Cargo
    Push-Location $Root
    try { Invoke-Checked $Py @("-m", "pytest", "-q", "-p", "no:cacheprovider") } finally { Pop-Location }
    Invoke-Checked cargo @("test", "--locked", "--manifest-path", (Join-Path $Clients "Cargo.toml"), "--workspace")
  }
  "e2e" {
    Assert-Venv
    Assert-Cargo
    $env:FREEFALL_WINDOWS_E2E = "1"
    $env:FREEFALL_PYTHON = $Py
    $base = @("test", "--locked", "--manifest-path", (Join-Path $Clients "Cargo.toml"), "-p", "freefall-windows", "--test", "e2e_windows", "--")
    $tests = & cargo @base --list --format terse | ForEach-Object { if ($_ -match '^(.+): test$') { $Matches[1] } }
    if (-not $tests) { throw "no e2e tests listed" }
    # One process per test: win::init and win::backends run once per process,
    # as in the client; a second time in one process is not supported.
    foreach ($t in $tests) {
      Write-Host "== $t"
      Invoke-Checked cargo ($base + @("--exact", $t, "--test-threads=1", "--nocapture"))
    }
    # The tray's tests that open real message boxes.
    Invoke-Checked cargo @("test", "--locked", "--manifest-path", (Join-Path $Clients "Cargo.toml"), "-p", "freefall-windows", "--bin", "freefall-tray", "--", "desktop::", "--test-threads=1", "--nocapture")
  }
}
