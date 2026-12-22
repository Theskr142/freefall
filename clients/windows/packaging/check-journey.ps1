# Called only by the fork's hosted install check. A whole visit to the
# installed app with a scripted planner and no key: open an app with --open,
# start the tray, let Guide open an app after a yes, press Stop in the middle
# of a task, lose the brain during a task, run one more, then Quit.
#
# It runs without administrator rights, as people do (Freefall opens no app
# with them): the tray and --open are started by a scheduled task with the
# user's normal rights. No simulated input outside this check's own console.

$JourneyLimited = @'
param([string] $Bin, [string] $Dir)
$ErrorActionPreference = "Stop"
try {
  Add-Type -Namespace FreefallJourney -Name Console -MemberDefinition @"
[StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)] public struct INPUT_RECORD {
  [FieldOffset(0)] public ushort EventType;
  [FieldOffset(4)] public int KeyDown;
  [FieldOffset(8)] public ushort Repeat;
  [FieldOffset(10)] public ushort Key;
  [FieldOffset(12)] public ushort Scan;
  [FieldOffset(14)] public char Char;
  [FieldOffset(16)] public uint State;
}
[DllImport("kernel32.dll")] public static extern IntPtr GetStdHandle(int which);
[DllImport("kernel32.dll", SetLastError = true)] public static extern bool WriteConsoleInputW(IntPtr input, INPUT_RECORD[] records, uint count, out uint written);
public static bool Type(string text) {
  var records = new INPUT_RECORD[text.Length * 2];
  for (int i = 0; i < records.Length; i++) {
    char c = text[i / 2];
    records[i].EventType = 1;
    records[i].KeyDown = i % 2 == 0 ? 1 : 0;
    records[i].Repeat = 1;
    records[i].Key = c == '\r' ? (ushort)13 : (ushort)char.ToUpperInvariant(c);
    records[i].Char = c;
  }
  uint written;
  return WriteConsoleInputW(GetStdHandle(-10), records, (uint)records.Length, out written) && written == records.Length;
}
"@
  $Client = Join-Path $Bin "freefall-windows.exe"
  $Said = Join-Path $Dir "open-err.txt"
  $Open = Start-Process -FilePath $Client -ArgumentList "--open", "Calculator" -NoNewWindow -PassThru `
    -RedirectStandardError $Said -RedirectStandardOutput (Join-Path $Dir "open-out.txt")
  $null = $Open.Handle  # keeps the exit code
  $Timer = [Diagnostics.Stopwatch]::StartNew()
  $Asked = $false
  while (-not $Open.HasExited -and $Timer.ElapsedMilliseconds -lt 30000) {
    $Stream = [IO.File]::Open($Said, "Open", "Read", "ReadWrite")
    try { $Text = (New-Object IO.StreamReader $Stream).ReadToEnd() } finally { $Stream.Dispose() }
    if (-not $Asked -and $Text.Contains("press Enter")) {
      $Asked = $true
      if (-not [FreefallJourney.Console]::Type("y`r")) { throw "could not type in this console" }
    }
    Start-Sleep -Milliseconds 100
  }
  if (-not $Open.HasExited) { $Open.Kill(); throw "--open did not end in 30 s" }
  Set-Content -LiteralPath (Join-Path $Dir "open-code.txt") -Value $Open.ExitCode
  # Only the tray and its children get the scripted planner.
  $env:FREEFALL_PROVIDER = "fake:journey"
  $env:FREEFALL_FAKE_SCRIPT_FILE = Join-Path $Dir "reply.txt"
  $env:FREEFALL_FAKE_TTFT_MS = "500"
  $env:FREEFALL_DECIDER = "local"
  $Tray = Start-Process -FilePath (Join-Path $Bin "freefall-tray.exe") -PassThru
  Set-Content -LiteralPath (Join-Path $Dir "tray.tmp") -Value $Tray.Id
  Move-Item -LiteralPath (Join-Path $Dir "tray.tmp") -Destination (Join-Path $Dir "tray.txt")
  $Tray.WaitForExit()
} catch {
  Set-Content -LiteralPath (Join-Path $Dir "failed.txt") -Value "$_"
}
'@

function Invoke-Journey([string] $InstallDir) {
  $Bin = Join-Path $InstallDir "bin"
  if ($env:RUNNER_ENVIRONMENT -ne "github-hosted" -or $env:GITHUB_REPOSITORY -ne "Theskr142/freefall" -or
      $env:GITHUB_WORKFLOW -ne "Windows build") { throw "the journey requires the hosted fork build" }
  Add-Type -Namespace FreefallJourney -Name Win -MemberDefinition @"
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
[DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
[DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW", CharSet = CharSet.Unicode)] public static extern IntPtr Read(IntPtr hwnd, uint msg, IntPtr wp, System.Text.StringBuilder lp, uint flags, uint timeout, out IntPtr result);
[DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW", CharSet = CharSet.Unicode)] public static extern IntPtr Send(IntPtr hwnd, uint msg, IntPtr wp, string lp, uint flags, uint timeout, out IntPtr result);
"@
  $Zero = [IntPtr]::Zero
  $Command = 0x0111

  function Read-Text([IntPtr] $Window) {
    $Text = New-Object System.Text.StringBuilder 200001
    $Result = $Zero
    if ($Zero -eq [FreefallJourney.Win]::Read($Window, 0x000D, [IntPtr]200000, $Text, 2, 5000, [ref]$Result)) { return $null }
    $Text.ToString()
  }
  function Send-Text([IntPtr] $Window, [uint32] $Message, [IntPtr] $Number, $Text) {
    $Result = $Zero
    if ($Zero -eq [FreefallJourney.Win]::Send($Window, $Message, $Number, $Text, 2, 5000, [ref]$Result)) { throw "a control did not answer" }
  }
  function Wait-For([string] $What, [scriptblock] $Check, [int] $Seconds = 30) {
    $Timer = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
      $Found = & $Check
      if ($Found) { return $Found }
      if ($Timer.Elapsed.TotalSeconds -ge $Seconds) { throw "journey: no $What in $Seconds s" }
      Start-Sleep -Milliseconds 100
    }
  }
  # A message box titled Freefall of one of these processes.
  function Find-Box([int[]] $Owners) {
    $Box = $Zero
    while ($true) {
      $Box = [FreefallJourney.Win]::FindWindowExW($Zero, $Box, "#32770", "Freefall")
      if ($Box -eq $Zero) { return $null }
      $BoxPid = [uint32]0
      [void][FreefallJourney.Win]::GetWindowThreadProcessId($Box, [ref]$BoxPid)
      if ($Owners -contains $BoxPid) { return $Box }
    }
  }
  function Read-Box([IntPtr] $Box) {
    $Part = $Zero
    $Parts = while (($Part = [FreefallJourney.Win]::FindWindowExW($Box, $Part, "Static", [NullString]::Value)) -ne $Zero) { Read-Text $Part }
    ($Parts -join " ") -replace '\s+', ' '
  }
  function Get-Clients {
    @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $TrayPid AND Name = 'freefall-windows.exe'" | ForEach-Object ProcessId)
  }
  function Get-Brain {
    Get-CimInstance Win32_Process -Filter "ParentProcessId = $TrayPid AND Name = 'python.exe'" | ForEach-Object ProcessId | Select-Object -First 1
  }
  function Get-Calculator { @(Get-Process -Name win32calc, calc, CalculatorApp -ErrorAction SilentlyContinue) }
  function Close-Calculator {
    Get-Calculator | Stop-Process -Force
    $null = Wait-For "closed Calculator" { -not (Get-Calculator) }
  }
  function Press([int] $Id) {
    if (-not [FreefallJourney.Win]::PostMessageW($Window, $Command, [IntPtr]$Id, $Zero)) { throw "journey: button $Id" }
  }
  function Get-Status { Read-Text ([FreefallJourney.Win]::GetDlgItem($Window, 5)) }
  function Get-Log { "$(Read-Text ([FreefallJourney.Win]::GetDlgItem($Window, 106)))" }
  # What the log says since the current step began.
  function Get-News { $All = Get-Log; if ($All.Length -gt $script:Seen) { $All.Substring($script:Seen) } else { "" } }
  function Wait-Ready([int] $Seconds = 30) { $null = Wait-For "Ready" { "$(Get-Status)".StartsWith("Ready.") } $Seconds }

  # Type a request, press Run and say yes to sharing the screen.
  function Start-Task([string] $Text, [int] $Mode, [string] $Reply) {
    [IO.File]::WriteAllText((Join-Path $Dir "reply.txt"), $Reply)
    $script:Seen = (Get-Log).Length
    Send-Text ([FreefallJourney.Win]::GetDlgItem($Window, 102)) 0x014E ([IntPtr]$Mode) $null  # CB_SETCURSEL
    Send-Text ([FreefallJourney.Win]::GetDlgItem($Window, 101)) 0x000C $Zero $Text            # WM_SETTEXT
    Press 104
    $Box = Wait-For "sharing question for '$Text'" { Find-Box $TrayPid }
    if (-not [FreefallJourney.Win]::PostMessageW($Box, $Command, [IntPtr]6, $Zero)) { throw "journey: could not say yes" }
    $null = Wait-For "running task '$Text'" { "$(Get-Status)".StartsWith("Running.") }
  }
  function Assert-NoClient([string] $When) {
    $null = Wait-For "end of the client $When" { -not (Get-Clients) } 5
  }

  $Dir = [IO.Directory]::CreateTempSubdirectory("freefall-journey-").FullName
  $Task = "Freefall journey check"
  $TrayPid = 0
  $Window = $Zero
  $Log = $null
  $script:Seen = 0
  try {
    if (Get-Calculator) { throw "Calculator already runs" }
    $Script = Join-Path $Dir "limited.ps1"
    [IO.File]::WriteAllText($Script, $JourneyLimited)
    [IO.File]::WriteAllText((Join-Path $Dir "reply.txt"), "done `"nothing`"")
    $Action = New-ScheduledTaskAction -Execute (Get-Process -Id $PID).Path `
      -Argument "-NoProfile -ExecutionPolicy Bypass -File `"$Script`" -Bin `"$Bin`" -Dir `"$Dir`""
    $Who = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
    $null = Register-ScheduledTask -TaskName $Task -Action $Action -Principal $Who -Force
    Start-ScheduledTask -TaskName $Task

    # 1. --open, answered in its console.
    $null = Wait-For "started tray" {
      if (Test-Path -LiteralPath (Join-Path $Dir "failed.txt")) { throw "journey: $(Get-Content -Raw (Join-Path $Dir 'failed.txt'))" }
      Test-Path -LiteralPath (Join-Path $Dir "tray.txt")
    } 90
    $Code = [int](Get-Content -LiteralPath (Join-Path $Dir "open-code.txt"))
    $Said = "$(Get-Content -Raw -LiteralPath (Join-Path $Dir 'open-err.txt'))$(Get-Content -Raw -LiteralPath (Join-Path $Dir 'open-out.txt'))".Trim()
    Write-Host "journey: --open Calculator ended with $Code and said: $Said"
    if ($Code -ne 0) { throw "journey: --open failed" }
    $null = Wait-For "Calculator after --open" { Get-Calculator }
    Close-Calculator

    # 2. The tray gets Ready.
    $TrayPid = [int](Get-Content -LiteralPath (Join-Path $Dir "tray.txt"))
    $Window = Wait-For "task window" {
      $Found = [FreefallJourney.Win]::FindWindowExW($Zero, $Zero, "FreefallTray", "Freefall task")
      if ($Found -ne $Zero) { $Found }
    }
    $Timer = [Diagnostics.Stopwatch]::StartNew()
    Wait-Ready 90
    Write-Host "journey: Ready after $([Math]::Round($Timer.Elapsed.TotalSeconds, 1)) s"

    # 3. Guide asks, and opens the app after OK.
    $Guide = "open `"Calculator`"`n---`nsay `"Press 2, plus, 2.`"`ndone `"Showed how to add.`""
    Start-Task "open Calculator and show me how to add" 2 $Guide
    $Box = Wait-For "Guide's question" { $Of = Get-Clients; if ($Of) { Find-Box $Of } }
    $Question = Read-Box $Box
    Write-Host "journey: Guide asked: $Question"
    if (-not $Question.StartsWith("Open Calculator from the Start menu?")) { throw "journey: another question" }
    if (Get-Calculator) { throw "journey: Calculator opened before the answer" }
    if (-not [FreefallJourney.Win]::PostMessageW($Box, $Command, [IntPtr]1, $Zero)) { throw "journey: could not press OK" }
    $null = Wait-For "Calculator after OK" { Get-Calculator }
    $null = Wait-For "end of the Guide task" { (Get-News).Contains("Done.") }
    if (-not (Get-News).Contains("Press 2, plus, 2.")) { throw "journey: Guide did not go on after the app opened" }
    Wait-Ready
    Close-Calculator

    # 4. Stop while Guide asks: the question goes away and nothing opens.
    Start-Task "open Calculator" 2 $Guide
    $null = Wait-For "Guide's second question" { $Of = Get-Clients; if ($Of) { Find-Box $Of } }
    Press 105
    Assert-NoClient "after Stop during Guide's question"
    Wait-Ready
    if (Get-Calculator) { throw "journey: Calculator opened after Stop" }

    # 5. Stop in the middle of a task.
    $Long = "say `"Working on it.`"`nwait 10000`nwait 10000`nwait 10000`ndone `"finished`""
    Start-Task "a long task" 0 $Long
    $null = Wait-For "progress" { (Get-News).Contains("Working on it.") }
    $Timer.Restart()
    Press 105
    $null = Wait-For "Stopped" { (Get-News).Contains("Stopped") } 5
    Write-Host "journey: Stop took $($Timer.ElapsedMilliseconds) ms"
    Assert-NoClient "after Stop"
    Wait-Ready

    # 6. The brain ends during a task: the tray says so and starts it again.
    $Brain = Get-Brain
    if (-not $Brain) { throw "journey: the tray has no brain of its own" }
    Start-Task "another long task" 0 $Long
    $null = Wait-For "progress" { (Get-News).Contains("Working on it.") }
    $Timer.Restart()
    Stop-Process -Id $Brain -Force
    $null = Wait-For "word that the brain stopped" { (Get-News).Contains("The brain stopped") } 10
    Assert-NoClient "after the brain ended"
    $null = Wait-For "new brain" { $New = Get-Brain; $New -and $New -ne $Brain -and "$(Get-Status)".StartsWith("Ready.") } 90
    Write-Host "journey: Ready again $([Math]::Round($Timer.Elapsed.TotalSeconds, 1)) s after the brain ended"

    # 7. The next task works.
    Start-Task "one more task" 0 "say `"Here again.`"`ndone `"finished`""
    $null = Wait-For "end of the last task" { (Get-News).Contains("Done.") }
    Wait-Ready

    # 8. Quit takes everything along.
    $Hidden = [FreefallJourney.Win]::FindWindowExW([IntPtr](-3), $Zero, "FreefallTray", "Freefall tray")
    $Log = Get-Log
    if ($Hidden -eq $Zero -or -not [FreefallJourney.Win]::PostMessageW($Hidden, $Command, [IntPtr]4, $Zero)) { throw "journey: could not press Quit" }
    $null = Wait-For "end of everything after Quit" {
      -not (Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$InstallDir\", [StringComparison]::OrdinalIgnoreCase) })
    }
    Write-Host "journey: PASS"
  } finally {
    if ($null -eq $Log -and $Window -ne $Zero) {
      $Log = Get-Log
      Write-Host "journey: status '$(Get-Status)'"
    }
    if ($Log) { Write-Host "--- what the task window said ---`n$Log`n---" }
    Unregister-ScheduledTask -TaskName $Task -Confirm:$false -ErrorAction SilentlyContinue
    Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$InstallDir\", [StringComparison]::OrdinalIgnoreCase) } |
      Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Calculator | Stop-Process -Force -ErrorAction SilentlyContinue
  }
}
