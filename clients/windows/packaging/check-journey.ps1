# Called only by the fork's hosted install check. A whole visit to the
# installed app with written replies in place of a model and no key: open an app with --open,
# start the tray, let Guide open an app after a yes, press Stop in the middle
# of a task, lose the brain during a task, run one more, then Quit.
#
# It runs without administrator rights, as people do (Freefall opens no app
# with them). The hosted machine has only a full administrator, so the script
# below gets a copy of its token without those rights, as Windows makes one at
# sign-in elsewhere. No simulated input outside this check's own console.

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
  # Only the tray and its children use the model server below. (A fake: planner
  # cannot open an app in Guide.)
  $env:FREEFALL_PROVIDER = "openai-compatible:journey"
  $env:FREEFALL_OPENAI_COMPATIBLE_BASE_URL = "http://127.0.0.1:$(Get-Content -LiteralPath (Join-Path $Dir 'port.txt'))/v1"
  $env:FREEFALL_DECIDER = "local"
  $Tray = Start-Process -FilePath (Join-Path $Bin "freefall-tray.exe") -PassThru
  Set-Content -LiteralPath (Join-Path $Dir "tray.tmp") -Value $Tray.Id
  Move-Item -LiteralPath (Join-Path $Dir "tray.tmp") -Destination (Join-Path $Dir "tray.txt")
  $Tray.WaitForExit()
} catch {
  Set-Content -LiteralPath (Join-Path $Dir "failed.txt") -Value "$_"
}
'@

$JourneyModel = @'
# A model server on this machine only, with written replies: reply.txt holds
# one a turn, split by a line ---. The last one repeats; a new file starts over.
import http.server, json, os, sys, time

folder = sys.argv[1]
path = os.path.join(folder, "reply.txt")
state = [None, 0]


class Model(http.server.BaseHTTPRequestHandler):
    def reply(self, kind, body):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply("application/json", json.dumps({"object": "list", "data": [{"id": "journey"}]}).encode())

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        version = os.stat(path).st_mtime_ns
        if version != state[0]:
            state[:] = [version, 0]
        with open(path, encoding="utf-8") as f:
            turns = f.read().split("\n---\n")
        text = turns[min(state[1], len(turns) - 1)]
        state[1] += 1
        time.sleep(0.5)
        parts = [{"choices": [{"index": 0, "delta": {"content": text}}]}, {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}]
        self.reply("text/event-stream", "".join("data: " + json.dumps(p) + "\n\n" for p in parts).encode() + b"data: [DONE]\n\n")

    def log_message(self, *args):
        with open(os.path.join(folder, "model.log"), "a") as f:
            f.write(f"{self.command} {self.path} turn {state[1]}\n")


server = http.server.HTTPServer(("127.0.0.1", 0), Model)
with open(os.path.join(folder, "port.tmp"), "w") as f:
    f.write(str(server.server_address[1]))
os.replace(os.path.join(folder, "port.tmp"), os.path.join(folder, "port.txt"))
server.serve_forever()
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
  Add-Type -IgnoreWarnings -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
public static class FreefallJourneyLimited {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct STARTUPINFO {
    public int cb; public string reserved, desktop, title;
    public int x, y, width, height, columns, rows, fill, flags; public short show, reserved2;
    public IntPtr reserved3, input, output, error;
  }
  [StructLayout(LayoutKind.Sequential)] struct PROCESS_INFORMATION { public IntPtr process, thread; public int pid, tid; }
  [StructLayout(LayoutKind.Sequential)] struct LABEL { public IntPtr sid; public uint attributes; }
  [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool SaferCreateLevel(uint scope, uint level, uint flags, out IntPtr handle, IntPtr reserved);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool SaferComputeTokenFromLevel(IntPtr level, IntPtr token, out IntPtr limited, uint flags, IntPtr reserved);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool CreateRestrictedToken(IntPtr token, uint flags, uint disable, IntPtr sids, uint delete, IntPtr privileges, uint restrict, IntPtr more, out IntPtr limited);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr data, int size, out int needed);
  [DllImport("advapi32.dll", SetLastError = true)] static extern bool SetTokenInformation(IntPtr token, int kind, IntPtr data, int size);
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ConvertStringSidToSidW(string text, out IntPtr sid);
  [DllImport("advapi32.dll")] static extern int GetLengthSid(IntPtr sid);
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessAsUserW(IntPtr token, string app, StringBuilder line, IntPtr a, IntPtr b, bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFO start, out PROCESS_INFORMATION info);
  static void Must(bool ok) { if (!ok) throw new Win32Exception(); }
  static byte[] Read(IntPtr token, int kind, Action<IntPtr, int> use) {
    int size;
    GetTokenInformation(token, kind, IntPtr.Zero, 0, out size);
    IntPtr data = Marshal.AllocHGlobal(size);
    try {
      Must(GetTokenInformation(token, kind, data, size, out size));
      if (use != null) use(data, size);
      byte[] copy = new byte[size];
      Marshal.Copy(data, copy, 0, size);
      return copy;
    } finally { Marshal.FreeHGlobal(data); }
  }
  static bool Elevated(IntPtr token) { return BitConverter.ToInt32(Read(token, 20, null), 0) != 0; }
  static void Medium(IntPtr token) {
    LABEL label = new LABEL();
    Must(ConvertStringSidToSidW("S-1-16-8192", out label.sid));
    label.attributes = 0x20;
    int size = Marshal.SizeOf(label);
    IntPtr data = Marshal.AllocHGlobal(size);
    Marshal.StructureToPtr(label, data, false);
    Must(SetTokenInformation(token, 25, data, size + GetLengthSid(label.sid)));
  }
  public static string Start(string line, uint flags, out int pid) {
    IntPtr own, level, safer, lua;
    Must(OpenProcessToken(GetCurrentProcess(), 0xF01FF, out own));
    Must(SaferCreateLevel(2, 0x20000, 1, out level, IntPtr.Zero));
    Must(SaferComputeTokenFromLevel(level, own, out safer, 0, IntPtr.Zero));
    Must(CreateRestrictedToken(own, 4, 0, IntPtr.Zero, 0, IntPtr.Zero, 0, IntPtr.Zero, out lua));
    // What it makes belongs to the user, who can open it: owner and default access.
    foreach (int kind in new int[] { 4, 6 }) {
      int which = kind;
      Read(safer, kind, delegate(IntPtr data, int size) { Must(SetTokenInformation(lua, which, data, size)); });
    }
    Medium(safer);
    Medium(lua);
    string said = "administrator: this check " + Elevated(own) + ", its limited copy " + Elevated(lua) + ", the other kind " + Elevated(safer);
    IntPtr token = !Elevated(lua) || Elevated(safer) ? lua : safer;
    STARTUPINFO start = new STARTUPINFO();
    start.cb = Marshal.SizeOf(start);
    PROCESS_INFORMATION info;
    Must(CreateProcessAsUserW(token, null, new StringBuilder(line), IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, null, ref start, out info));
    CloseHandle(info.thread);
    CloseHandle(info.process);
    pid = info.pid;
    return said;
  }
}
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
    (($Parts -join " ") -replace '\s+', ' ').Trim()  # the icon is an empty part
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
  $LimitedPid = 0
  $Model = $null
  $NotOpened = $null
  $TrayPid = 0
  $Window = $Zero
  $Log = $null
  $script:Seen = 0
  try {
    if (Get-Calculator) { throw "Calculator already runs" }
    $Script = Join-Path $Dir "limited.ps1"
    [IO.File]::WriteAllText($Script, $JourneyLimited)
    [IO.File]::WriteAllText((Join-Path $Dir "reply.txt"), "done `"nothing`"")
    [IO.File]::WriteAllText((Join-Path $Dir "model.py"), $JourneyModel)
    $Model = Start-Process -FilePath (Join-Path $InstallDir "brain\python\python.exe") -NoNewWindow -PassThru `
      -ArgumentList "-I", "-B", "`"$(Join-Path $Dir 'model.py')`"", "`"$Dir`""
    $null = Wait-For "model server" { Test-Path -LiteralPath (Join-Path $Dir "port.txt") }
    $Line = "`"$((Get-Process -Id $PID).Path)`" -NoProfile -ExecutionPolicy Bypass -File `"$Script`" -Bin `"$Bin`" -Dir `"$Dir`""
    Write-Host "journey: $([FreefallJourneyLimited]::Start($Line, 0x10, [ref]$LimitedPid))"  # its own console

    # 1. --open, answered in its console.
    $null = Wait-For "started tray" {
      if (Test-Path -LiteralPath (Join-Path $Dir "failed.txt")) { throw "journey: $(Get-Content -Raw (Join-Path $Dir 'failed.txt'))" }
      if (-not (Get-Process -Id $LimitedPid -ErrorAction SilentlyContinue)) { throw "journey: the limited script ended early" }
      Test-Path -LiteralPath (Join-Path $Dir "tray.txt")
    } 90
    $Code = [int](Get-Content -LiteralPath (Join-Path $Dir "open-code.txt"))
    $Said = "$(Get-Content -Raw -LiteralPath (Join-Path $Dir 'open-err.txt'))$(Get-Content -Raw -LiteralPath (Join-Path $Dir 'open-out.txt'))".Trim()
    Write-Host "journey: --open Calculator ended with $Code and said: $Said"
    if ($Code -eq 0) {
      $null = Wait-For "Calculator after --open" { Get-Calculator }
      Close-Calculator
    } else {
      # The rest still tells something; the check fails at the end.
      $NotOpened = "journey: --open failed"
    }

    # 2. The tray gets Ready.
    $TrayPid = [int](Get-Content -LiteralPath (Join-Path $Dir "tray.txt"))
    $Window = Wait-For "task window" {
      $Found = [FreefallJourney.Win]::FindWindowExW($Zero, $Zero, "FreefallTray", "Freefall task")
      if ($Found -ne $Zero) { $Found }
    }
    $Timer = [Diagnostics.Stopwatch]::StartNew()
    Wait-Ready 90
    Write-Host "journey: Ready after $([Math]::Round($Timer.Elapsed.TotalSeconds, 1)) s"

    if (-not $NotOpened) {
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
    }

    # 5. Stop in the middle of a task.
    $Long = "say `"Working on it.`"`nwait 10000`nwait 10000`nwait 10000`ndone `"finished`""
    Start-Task "a long task" 0 $Long
    # What it says is shown when the task ends.
    $null = Wait-For "progress" { (Get-News).Contains("state: Working") }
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
    $null = Wait-For "progress" { (Get-News).Contains("state: Working") }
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
    Stop-Process -Id $Model.Id -Force  # it runs from the install folder too
    if ($Hidden -eq $Zero -or -not [FreefallJourney.Win]::PostMessageW($Hidden, $Command, [IntPtr]4, $Zero)) { throw "journey: could not press Quit" }
    $null = Wait-For "end of everything after Quit" {
      -not (Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$InstallDir\", [StringComparison]::OrdinalIgnoreCase) })
    }
    if ($NotOpened) { throw $NotOpened }
    Write-Host "journey: PASS"
  } finally {
    if ($null -eq $Log -and $Window -ne $Zero) {
      $Log = Get-Log
      Write-Host "journey: status '$(Get-Status)'"
    }
    if ($Log) { Write-Host "--- what the task window said ---`n$Log`n---" }
    if ($Model) { Stop-Process -Id $Model.Id -Force -ErrorAction SilentlyContinue }
    if ($LimitedPid) { Stop-Process -Id $LimitedPid -Force -ErrorAction SilentlyContinue }
    Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$InstallDir\", [StringComparison]::OrdinalIgnoreCase) } |
      Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Calculator | Stop-Process -Force -ErrorAction SilentlyContinue
  }
}
