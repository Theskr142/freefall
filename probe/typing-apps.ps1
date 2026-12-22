# Does Background typing arrive as typed, in the kinds of app people use? Our own windows and page only.
# Runner only: it opens windows, needs the keyboard focus and presses keys.
#   powershell -NoProfile -ExecutionPolicy Bypass -STA -File typing-apps.ps1 -Main old\type-into.exe -New new\type-into.exe -Out out.txt [-Load 8] [-Only wpf]
param([string]$Main, [string]$New, [string]$Out, [int]$Tries = 3, [int]$Load = 0, [string]$Only = '')
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only' }
$dir = Join-Path $env:RUNNER_TEMP ('typing-apps-' + $PID); New-Item -ItemType Directory -Force $dir | Out-Null
$app = @'
using System; using System.Text; using System.Threading; using System.Runtime.InteropServices;
using WF = System.Windows.Forms; using SW = System.Windows; using SC = System.Windows.Controls;
public static class App {
  static string Js(string s) { return "\"" + s.Replace("\r\n", "\\n").Replace("\r", "\\n").Replace("\n", "\\n").Replace("\t", "\\t") + "\""; }
  static string Say(string id, bool f, string a, string b, int clicks) { return "FF " + id + " " + (f ? "F" : "-") + " [" + Js(a) + (b == null ? "" : "," + Js(b)) + (clicks > 0 ? ",\"clicks " + clicks + "\"" : "") + "]"; }
  [STAThread] public static void Main(string[] a) {
    string kind = a[0], id = a[1]; int busy = int.Parse(a[2]); int clicks = 0; bool two = kind.EndsWith("fields");
    if (kind == "cover") { var c = new WF.Form { Text = "FF cover F", Width = 300, Height = 200, TopMost = true, StartPosition = WF.FormStartPosition.Manual, Left = 700, Top = 500 }; WF.Application.Run(c); return; }
    if (kind.StartsWith("forms")) {
      var f = new WF.Form { Width = 500, Height = 400, StartPosition = WF.FormStartPosition.Manual, Left = 20, Top = 20 };
      var x = new WF.TextBox { Multiline = !two, AcceptsReturn = !two, AcceptsTab = !two, Width = 400, Height = two ? 24 : 200, Top = 10, Left = 10 };
      var y = new WF.TextBox { Width = 400, Top = 230, Left = 10 }; f.Controls.Add(x); if (two) f.Controls.Add(y);
      if (two) { var b = new WF.Button { Top = 270, Left = 10, Text = "Default" }; b.Click += delegate { clicks++; }; f.Controls.Add(b); f.AcceptButton = b; }
      var t = new WF.Timer { Interval = 30 }; t.Tick += delegate { f.Text = Say(id, WF.Form.ActiveForm == f, x.Text, two ? y.Text : null, clicks); }; t.Start();
      WF.Application.Run(f); return; }
    var w = new SW.Window { Width = 500, Height = 400, Left = 20, Top = 20 };
    var p = new SC.StackPanel(); var u = new SC.TextBox { AcceptsReturn = !two, AcceptsTab = !two, Height = two ? 24 : 200 }; var v = new SC.TextBox();
    p.Children.Add(u); if (two) { p.Children.Add(v); var b = new SC.Button { IsDefault = true, Content = "Default" }; b.Click += delegate { clicks++; }; p.Children.Add(b); }
    w.Content = p; w.Loaded += delegate { SW.Input.Keyboard.Focus(u); };
    // busy: every key and character costs the app this long.
    if (busy > 0) SW.Interop.ComponentDispatcher.ThreadFilterMessage += delegate(ref SW.Interop.MSG m, ref bool h) { if (m.message >= 0x100 && m.message <= 0x109) Thread.Sleep(busy); };
    var s = new SW.Threading.DispatcherTimer { Interval = TimeSpan.FromMilliseconds(30) }; s.Tick += delegate { w.Title = Say(id, w.IsActive, u.Text, two ? v.Text : null, clicks); }; s.Start();
    new SW.Application().Run(w); }
}
'@
$refs = 'PresentationFramework', 'PresentationCore', 'WindowsBase', 'System.Xaml', 'System.Windows.Forms', 'System.Drawing'
$exe = Join-Path $dir 'ffapp.exe'
Add-Type -ReferencedAssemblies $refs -TypeDefinition $app -OutputAssembly $exe -OutputType WindowsApplication
$page = Join-Path $dir 'page.html'
@'
<!doctype html><meta charset="utf-8"><title>FF</title><body><script>
const kind = location.hash.slice(1).split('-')[0], id = location.hash.slice(1), log = [];
const add = t => { const e = document.createElement(t); document.body.append(e); return e; };
const fields = kind == 'fields' ? [add('input'), add('input')] : [add('textarea')];
if (kind == 'chat') fields[0].addEventListener('keydown', e => { if (e.key == 'Enter') { e.preventDefault(); log.push(fields[0].value); fields[0].value = ''; } });
fields[0].focus();
setInterval(() => { document.title = 'FF ' + id + ' ' + (document.hasFocus() ? 'F' : '-') + ' ' + JSON.stringify(log.concat(fields.map(f => f.value))); }, 30);
</script>
'@ | Set-Content -Encoding UTF8 $page
Add-Type -TypeDefinition @'
using System; using System.Diagnostics; using System.IO; using System.Text; using System.Threading; using System.Runtime.InteropServices;
public static class D {
  delegate bool Each(IntPtr h, IntPtr l);
  [StructLayout(LayoutKind.Explicit, Size = 40)] struct Key { [FieldOffset(0)] public int type; [FieldOffset(8)] public ushort vk; [FieldOffset(10)] public ushort scan; [FieldOffset(12)] public uint flags; }
  [DllImport("user32")] static extern bool EnumWindows(Each f, IntPtr l);
  [DllImport("user32")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32")] static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr h, out int p);
  [DllImport("user32")] static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32")] static extern uint SendInput(uint n, Key[] k, int size);
  static void Press(ushort vk, char c) { var d = new Key { type = 1, vk = vk, scan = vk == 0 ? c : (ushort)0, flags = vk == 0 ? 4u : 0u }; var u = d; u.flags |= 2; SendInput(2, new[] { d, u }, Marshal.SizeOf(typeof(Key))); }
  static string Title(IntPtr h) { var b = new StringBuilder(4000); GetWindowTextW(h, b, 4000); return b.ToString(); }
  static IntPtr Find(string start) { IntPtr w = IntPtr.Zero; EnumWindows(delegate(IntPtr h, IntPtr l) { if (IsWindowVisible(h) && Title(h).StartsWith(start)) { w = h; return false; } return true; }, IntPtr.Zero); return w; }
  static bool Front(IntPtr h) { for (int i = 0; i < 40 && GetForegroundWindow() != h; i++) { SetForegroundWindow(h); if (i % 5 == 4) Press(0x87, ' '); Thread.Sleep(50); } return GetForegroundWindow() == h; }
  static int n = 0;
  public static string Exe, Page, Dir, Edge, Fox; public static IntPtr Cover;
  static ProcessStartInfo Start(string kind, string id, int busy) {
    string[] k = kind.Split(' '); string url = new Uri(Page).AbsoluteUri + "#" + id;
    if (k[0] == "edge") return new ProcessStartInfo(Edge, "--user-data-dir=\"" + Dir + "\\edge\" --no-first-run --no-default-browser-check --disable-sync --app=\"" + url + "\"") { UseShellExecute = false };
    if (k[0] == "firefox") return new ProcessStartInfo(Fox, "-no-remote -profile \"" + Dir + "\\fox\" -new-window \"" + url + "\"") { UseShellExecute = false };
    return new ProcessStartInfo(Exe, "\"" + kind + "\" " + id + " " + busy) { UseShellExecute = false }; }
  // One fresh window, one text; what is in its boxes afterwards.
  static string Case(string kind, int busy, string[] lines, string with, bool behind, out string said) {
    said = ""; string id = kind.Substring(kind.LastIndexOf(' ') + 1) + "-" + (++n); var clock = Stopwatch.StartNew(); IntPtr w = IntPtr.Zero; Process.Start(Start(kind, id, busy));
    while (w == IntPtr.Zero && clock.ElapsedMilliseconds < 40000) { Thread.Sleep(50); w = Find("FF " + id + " "); }
    if (w == IntPtr.Zero) return "NOWINDOW";
    try {
      bool ok = Front(w); for (int i = 0; i < 60 && !Title(w).StartsWith("FF " + id + " F"); i++) Thread.Sleep(50);
      if (!ok || !Title(w).StartsWith("FF " + id + " F")) return "NOFOCUS";
      Thread.Sleep(200); if (behind && !Front(Cover)) return "NOCOVER"; if (behind) Thread.Sleep(200);
      if (with == "person") foreach (string l in lines) foreach (char c in l.Replace("\\n", "\n").Replace("\\t", "\t")) { if (c == '\n') Press(0xD, ' '); else if (c == '\t') Press(9, ' '); else Press(0, c); Thread.Sleep(60); }
      else { int pid; GetWindowThreadProcessId(w, out pid); string args = pid.ToString(); foreach (string l in lines) args += " \"" + l + "\"";
        var p = Process.Start(new ProcessStartInfo(with, args) { UseShellExecute = false, RedirectStandardOutput = true }); said = p.StandardOutput.ReadToEnd().Trim(); p.WaitForExit(); }
      string got = Title(w); int same = 0; while (same < 10) { Thread.Sleep(50); string t = Title(w); same = t == got ? same + 1 : 0; got = t; }
      int a = got.IndexOf('['), b = got.LastIndexOf(']'); return a < 0 || b < a ? got : got.Substring(a, b - a + 1);
    } finally { PostMessageW(w, 0x10, IntPtr.Zero, IntPtr.Zero); for (int i = 0; i < 40 && Find("FF " + id + " ") != IntPtr.Zero; i++) Thread.Sleep(50); if (kind.StartsWith("firefox")) Thread.Sleep(1500); } }
  public static void Run(string main, string now, string path, int tries, string only) {
    var kinds = new[] { "wpf multi", "wpf fields", "wpf busy", "forms multi", "forms fields", "edge area", "edge fields", "edge chat", "firefox area", "firefox fields" };
    var texts = new[] { new[] { "one line" }, new[] { "a\\tb" }, new[] { "a\\nb" }, new[] { "Dear team,\\n\\nThanks,\\n\\tMe" }, new[] { "a\\n", "b" } };
    foreach (string kind in kinds) { if (only != "" && !kind.StartsWith(only)) continue; if (kind.StartsWith("firefox") && Fox == "") continue;
      string k = kind == "wpf busy" ? "wpf multi" : kind; int busy = kind == "wpf busy" ? 5 : 0;
      foreach (string[] t in texts) { string said; string want = Case(k, busy, t, "person", false, out said);
        var line = new StringBuilder(kind + " \"" + string.Join("\" then \"", t) + "\" person=" + want);
        foreach (bool behind in new[] { false, true }) foreach (string exe in new[] { main, now }) { int ok = 0; string last = "", took = "";
          for (int i = 0; i < tries; i++) { string got = Case(k, busy, t, exe, behind, out said); if (got == want) ok++; else last = " [" + got + " " + said + "]"; took = said; }
          line.Append("  " + (behind ? "behind " : "front ") + (exe == main ? "main" : "new") + ":" + ok + "/" + tries + last + " (" + took + ")"); }
        Console.WriteLine(line); File.AppendAllText(path, line + "\r\n"); } } }
  public static void Cover_() { Process.Start(new ProcessStartInfo(Exe, "cover x 0") { UseShellExecute = false }); for (int i = 0; i < 200 && Cover == IntPtr.Zero; i++) { Thread.Sleep(50); Cover = Find("FF cover F"); } }
}
'@
$edge = @("${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe", "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
$fox = "$env:ProgramFiles\Mozilla Firefox\firefox.exe"; if (-not (Test-Path $fox)) { $fox = '' }
if ($fox) { New-Item -ItemType Directory -Force "$dir\fox" | Out-Null
  'user_pref("browser.aboutwelcome.enabled", false);', 'user_pref("browser.shell.checkDefaultBrowser", false);', 'user_pref("datareporting.policy.dataSubmissionEnabled", false);', 'user_pref("browser.startup.homepage_override.mstone", "ignore");', 'user_pref("termsofuse.bypassNotification", true);', 'user_pref("browser.sessionstore.resume_from_crash", false);' | Set-Content "$dir\fox\user.js" }
[D]::Exe = $exe; [D]::Page = $page; [D]::Dir = $dir; [D]::Edge = $edge; [D]::Fox = $fox; [D]::Cover_()
"cover window: $([D]::Cover)  edge: $((Get-Item $edge).VersionInfo.ProductVersion)  firefox: $(if ($fox) { (Get-Item $fox).VersionInfo.ProductVersion })  busy processes: $Load  cores: $env:NUMBER_OF_PROCESSORS"
$burn = 1..$Load | Where-Object { $Load -gt 0 } | ForEach-Object { Start-Process powershell -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', 'while ($true) { }' }
try { [D]::Run((Resolve-Path $Main).Path, (Resolve-Path $New).Path, $Out, $Tries, $Only) } finally { $burn | Stop-Process -Force -ErrorAction SilentlyContinue }
