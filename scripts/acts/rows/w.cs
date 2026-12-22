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
  public static bool IsFront(IntPtr h) { return GetForegroundWindow() == h; }
  public static bool Front(IntPtr h) { for (int i = 0; i < 40 && GetForegroundWindow() != h; i++) { SetForegroundWindow(h); if (i % 5 == 4) Press(0x87); Thread.Sleep(50); } return GetForegroundWindow() == h; }
  // The key with the released bit, its character right behind it, then the release.
  static void Key3(IntPtr h, int vk, int scan) { long d = 1L | ((long)scan << 16); PostMessageW(h, 0x100, (IntPtr)vk, (IntPtr)unchecked((int)(d | 0x80000000L))); PostMessageW(h, 0x102, (IntPtr)vk, (IntPtr)d); PostMessageW(h, 0x101, (IntPtr)vk, (IntPtr)unchecked((int)(d | 0xC0000000L))); }
  public static void Own(IntPtr h, string s) { foreach (char c in s) { if (c == '\r') Key3(h, 13, 0x1C); else if (c == ' ') Key3(h, 32, 0x39); else PostMessageW(h, 0x102, (IntPtr)c, (IntPtr)1); } }
  public static void Close(IntPtr h) { PostMessageW(h, 0x10, IntPtr.Zero, IntPtr.Zero); }
}
