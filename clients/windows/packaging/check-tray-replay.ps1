# Called only by the fork's hosted install check. No simulated keys, mouse,
# microphone or service. The installed loopback brain replays a fixed answer.
# This tests the sharing question, never approval of a planner action.
function Assert-ReplayTasks([string] $Directory, [int] $Expected) {
  $Count = 0
  foreach ($File in Get-ChildItem -LiteralPath $Directory -Filter "*.jsonl" -File) {
    $Events = @(Get-Content -LiteralPath $File.FullName | ConvertFrom-Json)
    $Tasks = @($Events | Where-Object type -eq "task_start")
    $Turns = @($Events | Where-Object type -eq "turn")
    $Ends = @($Events | Where-Object type -eq "run_done")
    if (!$Tasks.Count -and !$Turns.Count -and !$Ends.Count) { continue }  # connection check
    if ($Tasks.Count -ne 1 -or $Tasks[0].mode -ne "dry-run" -or
        $Turns.Count -ne 1 -or !$Turns[0].context.Contains("Control fixture") -or
        $Turns[0].context.Contains("Decline fixture") -or
        $Ends.Count -ne 1 -or $Ends[0].status -ne "done" -or $Ends[0].summary -ne "fixture complete") {
      throw "unexpected or unfinished task in installed tray replay"
    }
    $Count++
  }
  if ($Count -ne $Expected) { throw "expected $Expected completed dry runs, saw $Count" }
}

function Assert-ReplayQuestion([IntPtr] $Dialog, [string] $Question) {
  # A PowerShell $null passed to a string parameter can become an empty
  # title filter. Pass a null pointer to include controls with text, then
  # require the exact disclosure before answering the sharing question.
  $Body = [IntPtr]::Zero
  $HasText = $false
  for ($i = 0; $i -lt 4; $i++) {
    $Body = [FreefallCheck.User32]::FindWindowExW($Dialog, $Body, "Static", [NullString]::Value)
    if ($Body -eq [IntPtr]::Zero) { break }
    $Text = (Read-ReplayText $Body) -replace '\s+', ' '
    if ($Text -ceq $Question) { return }
    if ($Text) { $HasText = $true }
  }
  if (!$HasText) { throw "no disclosure text found in the sharing dialog" }
  throw "sharing disclosure differs from the expected local dry-run text"
}

function Invoke-TrayReplay {
  if ($env:RUNNER_ENVIRONMENT -ne "github-hosted" -or $env:GITHUB_REPOSITORY -ne "Theskr142/freefall" -or
      $env:GITHUB_WORKFLOW -ne "Windows build") { throw "tray replay requires the hosted fork build" }
  Add-Type -Namespace FreefallCheck -Name Replay -MemberDefinition @"
[DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hwnd, uint cmd);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageTimeoutW(IntPtr hwnd, uint msg, IntPtr wp, string lp, uint flags, uint timeout, out IntPtr result);
"@
  function Read-ReplayText([IntPtr] $Window) {
    $Text = New-Object System.Text.StringBuilder 8192
    $Result = [IntPtr]::Zero
    if ([IntPtr]::Zero -eq [FreefallCheck.User32]::SendMessageTimeoutW($Window, 0x000D, [IntPtr]8192, $Text, 2, 1000, [ref]$Result)) {
      throw "tray replay could not read a control"
    }
    $Text.ToString()
  }
  function Wait-Replay([string] $Step, [scriptblock] $Check) {
    $Timer = [Diagnostics.Stopwatch]::StartNew()
    do {
      if ($Tray.HasExited -or $Brain.HasExited) { throw "tray or brain exited during $Step" }
      if (& $Check) { return }
      Start-Sleep -Milliseconds 100
    } while ($Timer.ElapsedMilliseconds -lt 30000)
    throw "timed out waiting for $Step"
  }
  function Get-TaskPrompt {
    # GW_ENABLEDPOPUP returns the task window itself if it has no popup.
    $Popup = [FreefallCheck.Replay]::GetWindow($TaskWindow, 6)
    if ($Popup -eq $TaskWindow -or $Popup -eq [IntPtr]::Zero) { return [IntPtr]::Zero }
    if ((Get-WindowPid $Popup) -ne $Tray.Id -or [FreefallCheck.Replay]::GetWindow($Popup, 4) -ne $TaskWindow) {
      throw "unexpected tray dialog owner"
    }
    $Popup
  }
  $Edit = [FreefallCheck.User32]::GetDlgItem($TaskWindow, 101)
  $Mode = [FreefallCheck.User32]::GetDlgItem($TaskWindow, 102)
  $Log = [FreefallCheck.User32]::GetDlgItem($TaskWindow, 106)
  $Ready = "Ready. Esc twice stops a task."
  $Question = "This task shares your full screen (display 1) and the text of that app with the brain on this computer while it runs." +
    " hosted services: none, the brain's planner, safety check and speech-to-text stay on this computer" +
    " Esc twice stops everything. Start the task?"
  foreach ($Request in "Decline fixture", "Control fixture") {
    $Control = $Request -eq "Control fixture"
    if ((Read-ReplayText $StatusControl) -ne $Ready -or (Get-TaskPrompt) -ne [IntPtr]::Zero) {
      throw "tray is not idle before $Request"
    }
    $Result = [IntPtr]::Zero
    if ([IntPtr]::Zero -eq [FreefallCheck.Replay]::SendMessageTimeoutW($Edit, 0x000C, [IntPtr]::Zero, $Request, 2, 1000, [ref]$Result) -or
        $Result -eq [IntPtr]::Zero -or (Read-ReplayText $Edit) -ne $Request) { throw "cannot set the fixture text" }
    # CB_GETCURSEL must be the tray's first mode (dry-run).
    if ([IntPtr]::Zero -eq [FreefallCheck.Replay]::SendMessageTimeoutW($Mode, 0x0147, [IntPtr]::Zero, $null, 2, 1000, [ref]$Result) -or
        $Result -ne [IntPtr]::Zero -or (Read-ReplayText $Mode) -ne "Dry-run: plan and show, touch nothing") {
      throw "tray replay requires dry-run"
    }
    if (![FreefallCheck.User32]::PostMessageW($TaskWindow, 0x0111, [IntPtr]104, [IntPtr]::Zero)) { throw "Run failed" }
    Wait-Replay "sharing question" { (Get-TaskPrompt) -ne [IntPtr]::Zero }
    $Dialog = Get-TaskPrompt
    if ($Dialog -eq [IntPtr]::Zero) { throw "sharing question disappeared" }
    if ((Read-ReplayText $Dialog) -cne "Freefall") { throw "wrong dialog title for $Request" }
    Assert-ReplayQuestion $Dialog $Question
    if ((Get-TaskPrompt) -ne $Dialog) { throw "sharing dialog changed for $Request" }
    if (!(Read-ReplayText $Log).Contains("> $Request")) { throw "missing request in tray log for $Request" }
    $Answer = if ($Control) { 6 } else { 7 } # IDYES for the dry-run control only, otherwise IDNO
    $Button = [FreefallCheck.User32]::GetDlgItem($Dialog, $Answer)
    if ($Button -eq [IntPtr]::Zero -or ![FreefallCheck.User32]::PostMessageW($Dialog, 0x0111, [IntPtr]$Answer, $Button)) {
      throw "cannot answer the sharing question"
    }
    if ($Control) {
      Wait-Replay "running status" { (Read-ReplayText $StatusControl) -eq "Running. Esc twice stops everything." }
      Wait-Replay "recorded reply" {
        $Lines = (Read-ReplayText $Log) -split '\r?\n'
        $Lines -contains "say: fixture reply" -and $Lines -contains "Done."
      }
    } else {
      Wait-Replay "explicit decline" { (Read-ReplayText $Log).Contains("Not started: nothing was shared.") }
    }
    Wait-Replay "idle tray" { (Read-ReplayText $StatusControl) -eq $Ready -and (Get-TaskPrompt) -eq [IntPtr]::Zero }
    $Clients = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($Tray.Id) AND Name = 'freefall-windows.exe'" -OperationTimeoutSec 5)
    if ($Clients.Count) { throw "a client remained after $Request" }
    Assert-ReplayTasks $ReplayDir ([int]$Control)
    Write-Host "tray replay: $Request returned to Ready, $([int]$Control) completed dry runs"
  }
}
