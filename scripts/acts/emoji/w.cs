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
  [DllImport("user32")] static extern bool GetWindowRect(IntPtr h, int[] r);
  [DllImport("user32")] static extern bool MoveWindow(IntPtr h, int x, int y, int w, int t, bool paint);
  public static void Move(IntPtr h, int x, int y, int w, int t) { MoveWindow(h, x, y, w, t, true); }
  public static string Spot(IntPtr h) { var r = new int[4]; GetWindowRect(h, r); return "@" + (r[0] + 150) + "," + (r[1] + (r[3] - r[1]) * 35 / 100); }
  public static void Close(IntPtr h) { PostMessageW(h, 0x10, IntPtr.Zero, IntPtr.Zero); }
}
