<#
.SYNOPSIS
  Install the built Freefall MSI, check what a user sees, then remove it.

.DESCRIPTION
  For a throwaway Windows machine (the msi CI job), run as administrator. It
  installs the MSI silently and checks:
  - Apps and features lists Freefall (an uninstall entry named Freefall, with
    its version and the uninstall command);
  - the Start menu entry "Freefall" points at freefall.cmd in the install folder,
    and "Freefall (tray)" at bin\freefall-tray.exe, which is there;
  - the tray started from that entry opens its task window, starts its own
    brain from the install folder (the status line says Ready, and the
    brain's python is the tray's child, given the saved push-to-talk
    speech-to-text), and its Quit closes the tray and
    that brain (nothing from the install folder keeps running);
  - the installed files are there, and the installed brain imports, with the
    parts of pywin32 that mcp uses;
  - the exact installed client and bundled brain complete a loopback --fake
    handshake without a task or a frame (not a Start menu launch);
  - bin\ is on the machine PATH, and freefall-brain.cmd and freefall-windows.exe
    found by name there are the installed ones;
  - the install writes no "Start when I sign in" entry (the tray's value in the
    user's Run key);
  - removing it takes away the entry, both Start menu entries, the folder, the
    PATH entry and a sign-in entry the tray's menu item would have written.
  Both msiexec logs are written next to the MSI.

.EXAMPLE
  pwsh clients/windows/packaging/check-msi.ps1 -Msi clients/windows/packaging/out/Freefall-0.3.0-x64.msi
#>
param(
  [Parameter(Mandatory = $true)] [string] $Msi,
  # Default: the version in the file name build-msi.ps1 gives it.
  [string] $Version = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Msi = (Resolve-Path -LiteralPath $Msi).Path
if (-not $Version) {
  if ((Split-Path -Leaf $Msi) -notmatch '^Freefall-(\d+\.\d+\.\d+)-x64\.msi$') { throw "pass -Version: no version in the file name $Msi" }
  $Version = $Matches[1]
}
$Logs = Split-Path -Parent $Msi
$Repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..\..")).Path
$InstallDir = Join-Path $env:ProgramFiles "Freefall"
$Shortcut = Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\Freefall.lnk"
$TrayShortcut = Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\Freefall (tray).lnk"
# "Start when I sign in": the tray's value in the user's Run key.
$RunKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$RunValue = "Freefall tray"
$UninstallKeys = @(
  "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*",
  "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*"
)

function Get-AppsEntry {
  @(Get-ItemProperty -Path $UninstallKeys -ErrorAction SilentlyContinue |
    Where-Object { $_.PSObject.Properties["DisplayName"] -and $_.DisplayName -ceq "Freefall" })
}

function Invoke-Msiexec([string[]] $Arguments, [switch] $AllowAbsent) {
  $p = Start-Process -FilePath "msiexec.exe" -ArgumentList $Arguments -Wait -PassThru
  # 3010: done, a restart is needed to finish; 1641: done, a restart was started.
  # An install that fails before registering this exact MSI has nothing to remove.
  if ($AllowAbsent -and $p.ExitCode -eq 1605) { return }
  if ($p.ExitCode -notin @(0, 3010, 1641)) { throw "msiexec $($Arguments -join ' ') exited with $($p.ExitCode)" }
}

function Get-SignInEntry {
  $Item = Get-ItemProperty -LiteralPath $RunKey -Name $RunValue -ErrorAction SilentlyContinue
  if ($Item) { $Item.$RunValue } else { $null }
}
function Get-MachinePathEntries {
  @(([Environment]::GetEnvironmentVariable("Path", "Machine") + "") -split ";" |
    Where-Object { $_ } | ForEach-Object { $_.TrimEnd("\") })
}
$BinDir = Join-Path $InstallDir "bin"
if ((Get-AppsEntry) -or (Test-Path -LiteralPath $InstallDir) -or (Test-Path -LiteralPath $Shortcut) -or
    (Test-Path -LiteralPath $TrayShortcut) -or
    ((Get-MachinePathEntries) -contains $BinDir) -or ($null -ne (Get-SignInEntry))) {
  throw "this check needs a clean machine without a Freefall install, shortcut, PATH entry or sign-in entry"
}

Write-Host "MSI SHA-256: $((Get-FileHash -Algorithm SHA256 -LiteralPath $Msi).Hash)"
$InstallFailure = $null
$RemoveFailure = $null
$Installed = $false
try {
  Write-Host "install"
  Invoke-Msiexec @("/i", "`"$Msi`"", "/qn", "/norestart", "/l*v", "`"$(Join-Path $Logs 'install.log')`"")
  $Installed = $true

  $Entry = @(Get-AppsEntry)
  if ($Entry.Count -ne 1) { throw "Apps and features: expected one Freefall entry, found $($Entry.Count)" }
  $Entry = $Entry[0]
  if ($Entry.DisplayVersion -ne $Version) { throw "Apps and features: version $($Entry.DisplayVersion), expected $Version" }
  if ($Entry.Publisher -ne "Freefall") { throw "Apps and features: publisher '$($Entry.Publisher)'" }
  if (-not ($Entry.UninstallString -match "MsiExec\.exe")) { throw "Apps and features: no uninstall command ($($Entry.UninstallString))" }
  Write-Host "Apps and features: $($Entry.DisplayName) $($Entry.DisplayVersion)"

  foreach ($f in @("freefall.cmd", "freefall-brain.cmd", "bin\freefall-brain.cmd", "bin\freefall.cmd", "bin\freefall-windows.exe", "bin\freefall-tray.exe", "brain\python\python.exe", "LICENSE.txt")) {
    if (-not (Test-Path -LiteralPath (Join-Path $InstallDir $f))) { throw "missing after install: $f" }
  }

  # What a user types in a new CMD window finds the commands on PATH (public
  # #1105: freefall-brain.cmd was only in the install folder, not on PATH). A new
  # terminal reads PATH from the registry; this process still has the old one.
  # The installer adds bin\ to the machine PATH (System="yes"), and the
  # uninstall takes it away again (public #1131).
  if ((Get-MachinePathEntries) -notcontains $BinDir) { throw "machine PATH is missing $BinDir" }
  # cmd.exe and where.exe look in the current folder before PATH: run from one
  # with no launcher in it, so only the installed copy can answer (public #1131).
  Push-Location -LiteralPath $env:TEMP
  $OldPath = $env:Path
  $env:Path = [Environment]::GetEnvironmentVariable("Path", "Machine") + ";" + [Environment]::GetEnvironmentVariable("Path", "User")
  try {
    foreach ($Name in @("freefall-brain.cmd", "freefall.cmd", "freefall-windows.exe")) {
      $Found = @(& where.exe $Name 2>$null)
      if ($LASTEXITCODE -ne 0 -or -not $Found) { throw "$Name is not on PATH after install" }
      $Want = Join-Path $BinDir $Name
      if ($Found[0].Trim() -ne $Want) { throw "$Name resolves to '$($Found[0])', expected '$Want'" }
      Write-Host "on PATH: $Name -> $($Found[0])"
    }
    # By name, through the bin\ launcher, to the brain CLI: it answers --help.
    $Help = & cmd.exe /d /c "freefall-brain.cmd --help" | Out-String
    if ($LASTEXITCODE -ne 0 -or $Help -notmatch "usage") { throw "freefall-brain.cmd --help by name failed: $Help" }
    Write-Host "freefall-brain.cmd by name: returns help"
    # The command the app names when a speech model is not downloaded yet.
    $Help = & cmd.exe /d /c "freefall speech-model install --help" | Out-String
    if ($LASTEXITCODE -ne 0 -or $Help -notmatch "usage") { throw "freefall speech-model by name failed: $Help" }
    & cmd.exe /d /c "freefall run --help" | Out-Null
    if ($LASTEXITCODE -ne 2) { throw "freefall run by name was not refused (exit $LASTEXITCODE)" }
    Write-Host "freefall by name: runs speech-model, refuses run"
  } finally {
    $env:Path = $OldPath
    Pop-Location
  }
  # The launchers keep CRLF line ends (cmd can miss a goto label in LF-only files).
  $Launcher = [IO.File]::ReadAllText((Join-Path $InstallDir "freefall.cmd"))
  if ($Launcher -match "[^\r]`n") { throw "freefall.cmd was installed with LF-only line ends" }

  if (-not (Test-Path -LiteralPath $Shortcut)) { throw "no Start menu entry at $Shortcut" }
  $Link = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
  $Want = Join-Path $InstallDir "freefall.cmd"
  if ($Link.TargetPath -ne $Want) { throw "the Start menu entry points at '$($Link.TargetPath)', expected '$Want'" }
  Write-Host "Start menu: Freefall -> $($Link.TargetPath)"
  $TrayExe = Join-Path $BinDir "freefall-tray.exe"
  if (-not (Test-Path -LiteralPath $TrayShortcut)) { throw "no Start menu entry at $TrayShortcut" }
  $TrayLink = (New-Object -ComObject WScript.Shell).CreateShortcut($TrayShortcut)
  if ($TrayLink.TargetPath -ne $TrayExe) { throw "the tray's Start menu entry points at '$($TrayLink.TargetPath)', expected '$TrayExe'" }
  Write-Host "Start menu: Freefall (tray) -> $($TrayLink.TargetPath)"

  # Started from that entry's target, the installed tray opens its task
  # window and starts its brain; the tray menu's Quit (WM_COMMAND with
  # ID_QUIT to its message-only window) closes it and that brain, so nothing
  # from the install folder is left running for the uninstall. Both windows
  # must belong to the process started here.
  Add-Type -Namespace FreefallCheck -Name User32 -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageTimeoutW(IntPtr hwnd, uint msg, IntPtr wp, System.Text.StringBuilder lp, uint flags, uint timeout, out IntPtr result);
'@
  function Get-WindowPid([IntPtr] $Window) {
    $WindowPid = [uint32]0
    [void][FreefallCheck.User32]::GetWindowThreadProcessId($Window, [ref]$WindowPid)
    $WindowPid
  }
  # WM_GETTEXT with a time limit (SMTO_ABORTIFHUNG): a hung tray fails the
  # check instead of blocking it.
  function Get-ControlText([IntPtr] $Control, [uint32] $TimeoutMs) {
    $Text = New-Object System.Text.StringBuilder 256
    $Result = [IntPtr]::Zero
    $Sent = [FreefallCheck.User32]::SendMessageTimeoutW($Control, 0x000D, [IntPtr]256, $Text, 0x0002, $TimeoutMs, [ref]$Result)
    if ($Sent -eq [IntPtr]::Zero) { return $null }
    $Text.ToString()
  }
  $TrayIdQuit = 4
  $TrayIdStatus = 5
  $BrainExe = Join-Path $InstallDir "brain\python\python.exe"
  # A push-to-talk speech-to-text saved as the tray's Settings save it
  # ("off", which needs no key and no download): the brain the tray starts
  # must be given it.
  $TraySttFile = Join-Path $env:APPDATA "Freefall\tray-stt.txt"
  if (Test-Path -LiteralPath $TraySttFile) { throw "a tray speech-to-text setting is already saved at $TraySttFile" }
  # Only the fork's hosted job may exercise the sharing prompt. Keep the
  # existing launch and Quit smoke unchanged on every other machine.
  $Replay = $env:GITHUB_REPOSITORY -eq "Theskr142/freefall" -and $env:GITHUB_WORKFLOW -eq "Windows build"
  $TrayOptions = @{}
  if ($Replay) {
    if ($env:RUNNER_ENVIRONMENT -ne "github-hosted") { throw "tray replay requires a disposable hosted runner" }
    if (Test-Path -LiteralPath (Join-Path $env:APPDATA "Freefall\tray-provider.txt")) { throw "unexpected saved planner" }
    . (Join-Path $PSScriptRoot "check-tray-replay.ps1")
    $ReplayDir = [System.IO.Directory]::CreateTempSubdirectory("freefall-replay-").FullName
    $Reply = Join-Path $ReplayDir "reply.txt"
    [IO.File]::WriteAllLines($Reply, [string[]]@('say "fixture reply"', 'done "fixture complete"'))
    # Only the tray and its children inherit this replay. The delay keeps
    # Running observable even on a fast machine. No keys or model required.
    $TrayOptions.Environment = @{
      FREEFALL_PROVIDER = "fake:tray-replay"
      FREEFALL_FAKE_SCRIPT_FILE = $Reply
      FREEFALL_FAKE_TTFT_MS = "1500"
      FREEFALL_DECIDER = "local"
      FREEFALL_LOG_SESSIONS = "true"
      FREEFALL_RUNS_DIR = $ReplayDir
    }
  }
  $TrayClosed = $false
  try {
    # Written and started inside the try: the finally removes the setting
    # even if the tray cannot start.
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $TraySttFile) | Out-Null
    [System.IO.File]::WriteAllText($TraySttFile, "off")
    $Tray = Start-Process -FilePath $TrayLink.TargetPath -WorkingDirectory $InstallDir -PassThru @TrayOptions
    # Each wait has one deadline on a monotonic clock: every sleep and read
    # gets at most what is left of it, and a tray that exits ends the wait.
    $Watch = [System.Diagnostics.Stopwatch]::StartNew()
    $TaskWindow = [IntPtr]::Zero
    while ($TaskWindow -eq [IntPtr]::Zero) {
      if ($Tray.HasExited) { throw "the installed tray exited (code $($Tray.ExitCode)) before opening its task window" }
      $LeftMs = 30000 - $Watch.ElapsedMilliseconds
      if ($LeftMs -le 0) { break }
      Start-Sleep -Milliseconds ([Math]::Min(500, $LeftMs))
      $TaskWindow = [FreefallCheck.User32]::FindWindowW("FreefallTray", "Freefall task")
    }
    if ($TaskWindow -eq [IntPtr]::Zero) { throw "the installed tray opened no task window in 30 s" }
    if ((Get-WindowPid $TaskWindow) -ne $Tray.Id) { throw "the Freefall task window is not the started tray's (pid $(Get-WindowPid $TaskWindow), expected $($Tray.Id))" }
    # Quit once the brain has started: the tray stops a brain it holds, and
    # one still starting is not held yet. No brain is a failure here.
    $StatusControl = [FreefallCheck.User32]::GetDlgItem($TaskWindow, $TrayIdStatus)
    if ($StatusControl -eq [IntPtr]::Zero) { throw "the tray's task window has no status line" }
    $Status = ""
    $Watch.Restart()
    while (-not ($Status.StartsWith("Ready") -or $Status.StartsWith("No brain"))) {
      if ($Tray.HasExited) { throw "the installed tray exited (code $($Tray.ExitCode)) before its brain started" }
      $LeftMs = 90000 - $Watch.ElapsedMilliseconds
      if ($LeftMs -le 0) { break }
      Start-Sleep -Milliseconds ([Math]::Min(500, $LeftMs))
      $LeftMs = 90000 - $Watch.ElapsedMilliseconds
      if ($LeftMs -le 0) { break }
      $Read = Get-ControlText $StatusControl ([Math]::Min(1000, $LeftMs))
      if ($null -ne $Read) { $Status = $Read }
    }
    if (-not $Status.StartsWith("Ready")) { throw "the installed tray's brain did not start in 90 s (status: '$Status')" }
    Write-Host "tray status: $Status"
    # Ready also follows a brain that was already listening, which the tray
    # only uses. This one must be the tray's own: the install folder's
    # python, started by the tray.
    $Children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($Tray.Id)")
    $Brains = @($Children | Where-Object { $_.ExecutablePath -and [string]::Equals($_.ExecutablePath, $BrainExe, [StringComparison]::OrdinalIgnoreCase) })
    if ($Brains.Count -ne 1) {
      $Seen = ($Children | ForEach-Object { "$($_.Name) ($($_.ProcessId)) $($_.ExecutablePath)" }) -join ", "
      throw "Ready, but the tray did not start one brain from ${BrainExe} (its children: '$Seen')"
    }
    $Brain = Get-Process -Id $Brains[0].ProcessId
    Write-Host "tray brain: $BrainExe ($($Brain.Id))"
    $BrainLine = [string]$Brains[0].CommandLine
    if ($BrainLine -notmatch '\s--stt off(\s|$)') { throw "the tray's brain was not given the saved speech-to-text: $BrainLine" }
    Write-Host "tray brain speech-to-text: off, as saved"
    if ($Replay) { Invoke-TrayReplay }
    $TrayWindow = [FreefallCheck.User32]::FindWindowExW([IntPtr](-3), [IntPtr]::Zero, "FreefallTray", "Freefall tray")
    if ($TrayWindow -eq [IntPtr]::Zero) { throw "the installed tray has no tray window" }
    if ((Get-WindowPid $TrayWindow) -ne $Tray.Id) { throw "the Freefall tray window is not the started tray's (pid $(Get-WindowPid $TrayWindow), expected $($Tray.Id))" }
    if (-not [FreefallCheck.User32]::PostMessageW($TrayWindow, 0x0111, [IntPtr]$TrayIdQuit, [IntPtr]::Zero)) { throw "Quit could not be posted to the installed tray" }
    if (-not $Tray.WaitForExit(30000)) { throw "Quit did not close the installed tray in 30 s" }
    if (-not $Brain.WaitForExit(15000)) { throw "Quit closed the tray, but its brain ($($Brain.Id)) still runs after 15 s" }
    $TrayClosed = $true
    # Once both processes have exited no further task can be submitted.
    if ($Replay) { Assert-ReplayTasks $ReplayDir 1 }
    Write-Host "tray: started from its Start menu entry, opened its task window, started its own brain, closed it and the brain on Quit"
  } finally {
    Remove-Item -LiteralPath $TraySttFile -Force -ErrorAction SilentlyContinue
    # Whatever happened, nothing from the install folder may stay running:
    # the uninstall cannot remove files in use. A leftover after a clean
    # Quit is a failure; after an earlier failure it is only stopped.
    $InstallPrefix = $InstallDir.TrimEnd("\") + "\"
    for ($i = 0; $i -lt 20; $i++) {
      $Left = @(Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($InstallPrefix, [StringComparison]::OrdinalIgnoreCase) })
      if (-not $Left) { break }
      Start-Sleep -Milliseconds 500
    }
    if ($Left) {
      $Names = ($Left | ForEach-Object { "$($_.Name) ($($_.Id))" }) -join ", "
      $Left | Stop-Process -Force -ErrorAction SilentlyContinue
      if ($TrayClosed) { throw "still running from $InstallDir after the tray closed: $Names" }
      Write-Host "stopped what was left running from ${InstallDir}: $Names"
    }
  }

  if ($Replay) {
    . (Join-Path $PSScriptRoot "check-journey.ps1")
    Invoke-Journey $InstallDir
  }

  # The install never turns "Start when I sign in" on. Then the entry is
  # written as the tray's menu item writes it, for the uninstall to take away.
  if ($null -ne (Get-SignInEntry)) { throw "the install wrote a sign-in entry: $(Get-SignInEntry)" }
  # A clean runner profile may have no Run key. Create it only when absent.
  # Never replace an existing key or overwrite a value that appeared meanwhile.
  if (-not (Test-Path -LiteralPath $RunKey)) {
    New-Item -Path $RunKey | Out-Null
  }
  $SignInCommand = "`"$TrayExe`" --at-sign-in"
  New-ItemProperty -LiteralPath $RunKey -Name $RunValue -Value $SignInCommand -PropertyType String | Out-Null
  if ((Get-SignInEntry) -cne $SignInCommand) { throw "could not verify the sign-in entry before uninstall" }
  Write-Host "sign-in entry, as the tray writes it: $SignInCommand"

  $Python = Join-Path $InstallDir "brain\python\python.exe"
  & $Python -I -B -c "import freefall.cli, pywintypes, win32api, win32con, win32job, mcp.os.win32.utilities; print('installed brain imports')"
  if ($LASTEXITCODE -ne 0) { throw "the installed brain does not import" }

  & $Python -I -B (Join-Path $Repo "scripts\ci\check_installed_brain.py") $InstallDir
  if ($LASTEXITCODE -ne 0) { throw "the installed brain/client readiness check failed" }
} catch {
  $InstallFailure = $_
} finally {
  try {
    Write-Host "uninstall"
    Invoke-Msiexec @("/x", "`"$Msi`"", "/qn", "/norestart", "/l*v", "`"$(Join-Path $Logs 'uninstall.log')`"") -AllowAbsent:(-not $Installed)
    if (Get-AppsEntry) { throw "Apps and features still lists Freefall after uninstall" }
    if (Test-Path -LiteralPath $Shortcut) { throw "the Start menu entry is still there after uninstall" }
    if (Test-Path -LiteralPath $TrayShortcut) { throw "the tray's Start menu entry is still there after uninstall" }
    if (Test-Path -LiteralPath $InstallDir) { throw "$InstallDir is still there after uninstall" }
    if ((Get-MachinePathEntries) -contains $BinDir) { throw "machine PATH still has $BinDir after uninstall" }
    if ($null -ne (Get-SignInEntry)) { throw "the sign-in entry is still there after uninstall: $(Get-SignInEntry)" }
  } catch {
    $RemoveFailure = $_
  }
}
if ($InstallFailure -and $RemoveFailure) {
  throw "install check failed: $($InstallFailure.Exception.Message); cleanup also failed: $($RemoveFailure.Exception.Message)"
}
if ($InstallFailure) { throw $InstallFailure }
if ($RemoveFailure) { throw $RemoveFailure }
Write-Host "install check: PASS"
