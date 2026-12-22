using System; using System.Text; using System.Threading; using System.Runtime.InteropServices;
public static class W {
  delegate bool Each(IntPtr h, IntPtr l);
  [StructLayout(LayoutKind.Explicit, Size = 40)] struct Key { [FieldOffset(0)] public int type; [FieldOffset(8)] public ushort vk; [FieldOffset(10)] public ushort scan; [FieldOffset(12)] public uint flags; }
  [DllImport("user32")] static extern bool EnumWindows(Each f, IntPtr l);
  [DllImport("user32")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr h, out int p);
  [DllImport("user32")] static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32")] static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32")] static extern uint SendInput(uint n, Key[] k, int size);
  static void K(ushort vk, bool up) { SendInput(1, new[] { new Key { type = 1, vk = vk, flags = up ? 2u : 0u } }, Marshal.SizeOf(typeof(Key))); }
  public static void Press(params int[] vks) { foreach (int v in vks) K((ushort)v, false); Array.Reverse(vks); foreach (int v in vks) K((ushort)v, true); Thread.Sleep(400); }
  public static string Title(IntPtr h) { var b = new StringBuilder(1000); GetWindowTextW(h, b, 1000); return b.ToString(); }
  public static int Pid(IntPtr h) { int p; GetWindowThreadProcessId(h, out p); return p; }
  public static IntPtr Find(string cls, string title) { IntPtr w = IntPtr.Zero; EnumWindows(delegate(IntPtr h, IntPtr l) { var c = new StringBuilder(200); GetClassNameW(h, c, 200);
    if (IsWindowVisible(h) && (cls == "" || c.ToString() == cls) && Title(h).Contains(title)) { w = h; return false; } return true; }, IntPtr.Zero); return w; }
  public static bool Front(IntPtr h) { for (int i = 0; i < 40 && GetForegroundWindow() != h; i++) { SetForegroundWindow(h); if (i % 5 == 4) Press(0x87); Thread.Sleep(50); } return GetForegroundWindow() == h; }
  [DllImport("user32")] static extern bool SetCursorPos(int x, int y);
  [DllImport("user32")] static extern void mouse_event(uint f, int x, int y, int d, IntPtr e);
  delegate bool Each2(IntPtr h, IntPtr l);
  [DllImport("user32")] static extern bool EnumChildWindows(IntPtr p, Each f, IntPtr l);
  // A Store app's own process: its CoreWindow inside the frame.
  public static int Pid2(IntPtr h) { int r = Pid(h); var c = new StringBuilder(200); GetClassNameW(h, c, 200); if (c.ToString() == "ApplicationFrameWindow") EnumChildWindows(h, delegate(IntPtr k, IntPtr l) { var b = new StringBuilder(200); GetClassNameW(k, b, 200); if (b.ToString() == "Windows.UI.Core.CoreWindow") { r = Pid(k); return false; } return true; }, IntPtr.Zero); return r; }
  public static string[] Popups(int pid) { var o = new System.Collections.Generic.List<string>(); EnumWindows(delegate(IntPtr h, IntPtr l) { if (IsWindowVisible(h) && Pid(h) == pid) { var c = new StringBuilder(200); GetClassNameW(h, c, 200); string s = c.ToString(); if (s == "#32768" || s.Contains("Popup")) o.Add(s); } return true; }, IntPtr.Zero); return o.ToArray(); }
  public static void Mouse(int x, int y, string what) { SetCursorPos(x, y); Thread.Sleep(150); if (what == "scroll") mouse_event(0x800, 0, 0, -600, IntPtr.Zero); else { mouse_event(2, 0, 0, 0, IntPtr.Zero); Thread.Sleep(30); mouse_event(4, 0, 0, 0, IntPtr.Zero); } }
  [StructLayout(LayoutKind.Sequential)] struct P { public int x, y; }
  [DllImport("user32")] static extern IntPtr WindowFromPoint(P p);
  [DllImport("user32")] static extern IntPtr GetParent(IntPtr h);
  public static string At(int x, int y) { var o = new System.Collections.Generic.List<string>(); IntPtr h = WindowFromPoint(new P { x = x, y = y }); while (h != IntPtr.Zero && o.Count < 6) { var c = new StringBuilder(200); GetClassNameW(h, c, 200); o.Add(c.ToString()); h = GetParent(h); } return string.Join(" < ", o.ToArray()); }
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, StringBuilder l);
  public static string ChildText(IntPtr h, string cls) { var b = new StringBuilder(1000); SendMessageW(FindWindowExW(h, IntPtr.Zero, cls, null), 0xD, (IntPtr)1000, b); return b.ToString(); }
  public static bool IsFront(IntPtr h) { return GetForegroundWindow() == h; }
  public static void Close(IntPtr h) { PostMessageW(h, 0x10, IntPtr.Zero, IntPtr.Zero); }
  [StructLayout(LayoutKind.Sequential)] struct G { public int cb, flags; public IntPtr active, focus, capture, menu, move, caret; public int l, t, r, b; }
  [DllImport("user32")] static extern bool GetGUIThreadInfo(uint t, ref G g);
  static string Cls(IntPtr h) { if (h == IntPtr.Zero) return "0"; var c = new StringBuilder(200); GetClassNameW(h, c, 200); return c.ToString(); }
  static string One(IntPtr h) { int p; var g = new G { cb = Marshal.SizeOf(typeof(G)) }; return GetGUIThreadInfo(GetWindowThreadProcessId(h, out p), ref g) ? "focus=" + Cls(g.focus) + " caret=" + Cls(g.caret) + " active=" + Cls(g.active) : "no info"; }
  // What Windows says about the keyboard of the window's thread, and the window's children.
  public static string Gui(IntPtr h) { var o = new System.Collections.Generic.List<string>(); IntPtr core = IntPtr.Zero; EnumChildWindows(h, delegate(IntPtr k, IntPtr l) { string s = Cls(k) + (IsWindowVisible(k) ? "" : "(hidden)"); if (s.StartsWith("Windows.UI.Core.CoreWindow")) core = k; if (!o.Contains(s) && o.Count < 14) o.Add(s); return true; }, IntPtr.Zero);
    return Cls(h) + " " + One(h) + (core != IntPtr.Zero ? " core: " + One(core) : "") + " children=" + string.Join(",", o.ToArray()); }
}
