<#
.SYNOPSIS
  Install an update while Freefall is running, and start Freefall twice.

.DESCRIPTION
  For a throwaway Windows machine (the msi CI job), run as administrator, after
  check-msi.ps1 has left it clean. The update is a copy of the MSI with its own
  product and package codes, which is all that makes it another build.
  - tray: the installed tray runs with its own brain, and a second start shows
    the first one's window. Then the update is installed. No process from
    before it may be left, Apps and features lists Freefall once, no restart is
    needed, and one new tray comes back by itself, without a window, with a new
    brain and the saved setting.
  - terminal: the same with a brain that freefall-brain.cmd started. No tray
    ran, so none may start.
  - uninstall while the tray runs: nothing is left running or on disk.
  Every msiexec log is written next to the MSI.

.EXAMPLE
  pwsh clients/windows/packaging/check-msi-update.ps1 -Msi clients/windows/packaging/out/Freefall-0.3.0-x64.msi
#>
param([Parameter(Mandatory = $true)] [string] $Msi)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if ($env:RUNNER_ENVIRONMENT -ne "github-hosted") { throw "this check installs and removes Freefall: hosted runners only" }

$Msi = (Resolve-Path -LiteralPath $Msi).Path
$Logs = Split-Path -Parent $Msi
$InstallDir = Join-Path $env:ProgramFiles "Freefall"
$TrayExe = Join-Path $InstallDir "bin\freefall-tray.exe"
$BrainExe = Join-Path $InstallDir "brain\python\python.exe"
$SttFile = Join-Path $env:APPDATA "Freefall\tray-stt.txt"
if (Test-Path -LiteralPath $InstallDir) { throw "this check needs a machine without Freefall" }
Add-Type -Namespace FreefallUpdate -Name User32 -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageTimeoutW(IntPtr hwnd, uint msg, IntPtr wp, System.Text.StringBuilder lp, uint flags, uint timeout, out IntPtr result);
'@

function Invoke-Msiexec([string] $Verb, [string] $Package, [string] $Log) {
  $Watch = [System.Diagnostics.Stopwatch]::StartNew()
  $Arguments = @($Verb, "`"$Package`"", "/qn", "/norestart", "/l*v", "`"$(Join-Path $Logs $Log)`"")
  # Not -Wait: that also waits for what msiexec starts, and it starts the tray again.
  $Process = Start-Process -FilePath "msiexec.exe" -ArgumentList $Arguments -PassThru
  $null = $Process.Handle # without it ExitCode stays empty
  if (-not $Process.WaitForExit(600000)) { throw "msiexec $Verb $(Split-Path -Leaf $Package) did not end in 10 minutes" }
  $Code = $Process.ExitCode
  Write-Host "msiexec $Verb $(Split-Path -Leaf $Package): exit $Code after $([int]$Watch.Elapsed.TotalSeconds) s"
  $Code
}

# Another build of the same version: a new ProductCode and a new package code.
function New-Update([string] $Name) {
  $Path = Join-Path $Logs $Name
  Copy-Item -LiteralPath $Msi -Destination $Path
  $Installer = New-Object -ComObject WindowsInstaller.Installer
  $Database = $Installer.OpenDatabase($Path, 1)
  $Code = "{$([guid]::NewGuid().ToString().ToUpperInvariant())}"
  $View = $Database.OpenView("UPDATE ``Property`` SET ``Value`` = '$Code' WHERE ``Property`` = 'ProductCode'")
  $null = $View.Execute()
  $null = $View.Close()
  $Summary = $Database.SummaryInformation(1)
  $Summary.Property(9) = "{$([guid]::NewGuid().ToString().ToUpperInvariant())}"
  $null = $Summary.Persist()
  $null = $Database.Commit()
  foreach ($Object in @($View, $Summary, $Database, $Installer)) {
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($Object)
  }
  [GC]::Collect()
  [GC]::WaitForPendingFinalizers()
  $Path
}

function Get-Running {
  $Prefix = $InstallDir.TrimEnd("\") + "\"
  @(Get-CimInstance Win32_Process |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($Prefix, [StringComparison]::OrdinalIgnoreCase) })
}

function Show-Running([string] $When, $Processes) {
  Write-Host "$When, running from ${InstallDir}:"
  foreach ($p in $Processes) { Write-Host "  $($p.Name) ($($p.ProcessId)), parent $($p.ParentProcessId), since $($p.CreationDate.ToString('HH:mm:ss'))" }
}

# Start the tray and wait for its own brain. Returns the two process ids.
function Start-Tray {
  Wait-Tray (Start-Process -FilePath $TrayExe -WorkingDirectory $InstallDir -PassThru)
}

function Wait-Tray($Tray) {
  $Status = ""
  $Watch = [System.Diagnostics.Stopwatch]::StartNew()
  while (-not $Status.StartsWith("Ready")) {
    if ($Tray.HasExited) { throw "the tray exited (code $($Tray.ExitCode)) before its brain was ready" }
    if ($Watch.Elapsed.TotalSeconds -gt 120) { throw "the tray's brain was not ready in 120 s (status: '$Status')" }
    Start-Sleep -Milliseconds 500
    $Window = [FreefallUpdate.User32]::FindWindowW("FreefallTray", "Freefall task")
    if ($Window -eq [IntPtr]::Zero) { continue }
    $Text = New-Object System.Text.StringBuilder 256
    $Result = [IntPtr]::Zero
    $Control = [FreefallUpdate.User32]::GetDlgItem($Window, 5)
    [void][FreefallUpdate.User32]::SendMessageTimeoutW($Control, 0x000D, [IntPtr]256, $Text, 2, 1000, [ref]$Result)
    $Status = $Text.ToString()
  }
  $Brain = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($Tray.Id)" | Where-Object { $_.ExecutablePath -eq $BrainExe })
  if ($Brain.Count -ne 1) { throw "the tray is Ready but uses a brain it did not start: an old one still answers" }
  if ($Brain[0].CommandLine -notmatch '\s--stt off(\s|$)') { throw "the brain was not given the saved setting: $($Brain[0].CommandLine)" }
  Write-Host "tray $($Tray.Id) is ready with its own brain $($Brain[0].ProcessId)"
  @($Tray.Id, $Brain[0].ProcessId)
}

$Problems = @()
function Test-Update([string] $Name, [string] $Package) {
  $Before = @(Get-Running)
  if (-not $Before) { throw "${Name}: nothing was running before the update" }
  Show-Running "${Name}: before the update" $Before
  $Code = Invoke-Msiexec "/i" $Package "update-$Name.log"
  if ($Code -ne 0) { "${Name}: the update ended with $Code (3010: a restart is needed)" }
  Start-Sleep -Seconds 3
  $After = @(Get-Running)
  Show-Running "${Name}: after the update" $After
  $Old = @($After | Where-Object { $Before.ProcessId -contains $_.ProcessId })
  if ($Old) { "${Name}: still running from before the update: $(($Old | ForEach-Object { "$($_.Name) ($($_.ProcessId))" }) -join ', ')" }
  $Entries = @(Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*" |
    Where-Object { $_.PSObject.Properties["DisplayName"] -and $_.DisplayName -ceq "Freefall" })
  if ($Entries.Count -ne 1) { "${Name}: Apps and features lists Freefall $($Entries.Count) times" }
  foreach ($f in @($TrayExe, $BrainExe)) { if (-not (Test-Path -LiteralPath $f)) { "${Name}: missing after the update: $f" } }
}

# The tray that Windows Installer started again: one, with only its icon.
function Get-TrayBack {
  $Watch = [System.Diagnostics.Stopwatch]::StartNew()
  do {
    Start-Sleep -Milliseconds 500
    $Trays = @(Get-Running | Where-Object { $_.ExecutablePath -eq $TrayExe })
  } while (-not $Trays -and $Watch.Elapsed.TotalSeconds -lt 30)
  if ($Trays.Count -ne 1) { throw "$($Trays.Count) trays run" }
  Write-Host "back by itself: $($Trays[0].CommandLine)"
  $Ids = Wait-Tray (Get-Process -Id $Trays[0].ProcessId)
  if ([FreefallUpdate.User32]::IsWindowVisible([FreefallUpdate.User32]::FindWindowW("FreefallTray", "Freefall task"))) {
    throw "its task window opened by itself"
  }
  $Ids
}

$Installed = $Msi
try {
  if ((Invoke-Msiexec "/i" $Msi "update-first.log") -ne 0) { throw "the first install failed" }
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $SttFile) | Out-Null
  [IO.File]::WriteAllText($SttFile, "off")

  $First = Start-Tray
  $Second = Start-Process -FilePath $TrayExe -WorkingDirectory $InstallDir -PassThru
  if (-not $Second.WaitForExit(20000)) { $Problems += "a second start did not end by itself" }
  $Trays = @(Get-Running | Where-Object { $_.ExecutablePath -eq $TrayExe })
  if ($Trays.Count -ne 1 -or $Trays[0].ProcessId -ne $First[0]) { $Problems += "after a second start $($Trays.Count) trays run" }
  Write-Host "second start: ended, one tray runs"

  $Update = New-Update "Freefall-update-1.msi"
  $Problems += @(Test-Update "tray" $Update)
  $Installed = $Update
  try { [void](Get-TrayBack) } catch { $Problems += "tray, after the update: $($_.Exception.Message)" }
  Get-Running | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Start-Sleep -Seconds 2

  $Console = Start-Process -FilePath "cmd.exe" -ArgumentList '/d', '/c', "`"`"$InstallDir\freefall-brain.cmd`" --port 8765`"" -PassThru
  $Watch = [System.Diagnostics.Stopwatch]::StartNew()
  while (-not (Get-NetTCPConnection -LocalPort 8765 -State Listen -ErrorAction SilentlyContinue)) {
    if ($Console.HasExited) { throw "the brain in a terminal ended (code $($Console.ExitCode)) before it listened" }
    if ($Watch.Elapsed.TotalSeconds -gt 90) { throw "the brain in a terminal did not listen in 90 s" }
    Start-Sleep -Milliseconds 500
  }
  $Update = New-Update "Freefall-update-2.msi"
  $Problems += @(Test-Update "terminal" $Update)
  $Installed = $Update
  Write-Host "terminal window still open: $(-not $Console.HasExited)"
  if (Get-Running | Where-Object { $_.ExecutablePath -eq $TrayExe }) { $Problems += "terminal: a tray started that did not run before" }
  try { [void](Start-Tray) } catch { $Problems += "tray, started after the terminal case: $($_.Exception.Message)" }

  $Code = Invoke-Msiexec "/x" $Update "update-uninstall.log"
  if ($Code -ne 0) { $Problems += "uninstall while the tray runs ended with $Code" }
  Start-Sleep -Seconds 5
  $Left = @(Get-Running)
  Show-Running "uninstall: after it" $Left
  if ($Left) { $Problems += "uninstall: $($Left.Count) programs still run" }
  if (Test-Path -LiteralPath $InstallDir) { $Problems += "uninstall: $InstallDir is still there" }
} finally {
  Get-Running | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  Start-Sleep -Seconds 2
  if (Test-Path -LiteralPath $InstallDir) { [void](Invoke-Msiexec "/x" $Installed "update-remove.log") }
  Remove-Item -LiteralPath $SttFile -Force -ErrorAction SilentlyContinue
  foreach ($Log in @(Get-ChildItem -LiteralPath $Logs -Filter "update-*.log")) {
    Write-Host "--- $($Log.Name)"
    Select-String -LiteralPath $Log.FullName -Pattern "RESTART MANAGER|RestartManager|in use|must be restarted|Reboot" |
      Select-Object -First 25 | ForEach-Object { Write-Host "  $($_.Line.Trim())" }
  }
  Remove-Item -Path (Join-Path $Logs "Freefall-update-*.msi") -Force -ErrorAction SilentlyContinue
}
if ($Problems) { throw "update check: $($Problems -join '; ')" }
Write-Host "update check: PASS"
