// A small app whose content is a web page of its own, for the web content
// check: one button of the window itself, and below it a page with one button
// and one field. --visual puts the page in without an inner window, the
// second way Microsoft describes ("visual hosting").
// It prints `ready ...` once the page is there and `title: ...` whenever the
// page changes its title, and reads commands from its input:
//   front        come to the front, with the page's field ready to type in
//   behind HWND  put that window in front instead
//   button       move the page's own focus to its button
// Nothing is loaded from the network.
using System.Reflection;
using System.Runtime.InteropServices;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

static class Program
{
    [STAThread]
    static void Main(string[] args)
    {
        Application.SetHighDpiMode(HighDpiMode.PerMonitorV2);
        Application.EnableVisualStyles();
        Application.Run(new PageForm(args.Contains("--visual")));
    }

    public static void Say(string line)
    {
        Console.Out.WriteLine(line);
        Console.Out.Flush();
    }
}

class PageForm : Form
{
    const string Html = """
        <!doctype html><title>page ready</title>
        <style>html,body{margin:0;height:100%;overflow:hidden}
        button{display:block;width:100%;height:60%;font-size:32px}
        input,select{display:block;box-sizing:border-box;width:100%;height:20%;font-size:24px}
        select,#s{height:10%}</style>
        <button id="b">Press the page</button><input id="f" aria-label="Page field">
        <select id="c" aria-label="Page choice"><option>One</option><option>Two</option><option>Three</option></select>
        <input id="s" type="password" aria-label="Page secret" value="made up">
        <script>
        let n = 0, w = 0;
        const say = () => { document.title = `presses=${n} wheel=${w} field=[${f.value}] on=${document.activeElement.id} focused=${document.hasFocus()}`; };
        b.onclick = () => { n++; say(); };
        f.oninput = say; f.onfocus = say; b.onfocus = say;
        window.onfocus = say; window.onblur = say;
        window.addEventListener("wheel", () => { w++; say(); });
        </script>
        """;

    readonly WebView2 windowed;
    readonly VisualHost visual;
    CoreWebView2 page;

    public PageForm(bool useVisual)
    {
        Text = "loading";
        StartPosition = FormStartPosition.Manual;
        Bounds = new Rectangle(340, 140, 620, 500);
        Control content = useVisual ? visual = new VisualHost() : windowed = new WebView2();
        content.Dock = DockStyle.Fill;
        Controls.Add(content);
        Controls.Add(new Button { Text = "Window button", Dock = DockStyle.Top, Height = 40 });
        Shown += async (_, _) =>
        {
            try { await Start(content); }
            catch (Exception e) { Program.Say("failed: " + e.ToString().ReplaceLineEndings(" ")); Close(); }
        };
        var end = new System.Windows.Forms.Timer { Interval = 300_000, Enabled = true };
        end.Tick += (_, _) => Close();
    }

    async Task Start(Control content)
    {
        var data = Path.Combine(Path.GetTempPath(), "freefall-webpage-" + Environment.ProcessId);
        var env = await CoreWebView2Environment.CreateAsync(null, data);
        if (visual != null) page = await visual.Start(env);
        else { await windowed.EnsureCoreWebView2Async(env); page = windowed.CoreWebView2; }
        page.DocumentTitleChanged += (_, _) => { Text = page.DocumentTitle; Program.Say("title: " + page.DocumentTitle); };
        page.NavigationCompleted += (_, _) =>
        {
            var at = content.RectangleToScreen(content.ClientRectangle);
            Program.Say($"ready pid={Environment.ProcessId} hwnd={(long)Handle} content={(long)content.Handle} "
                + $"button={at.X + at.Width / 2},{at.Y + at.Height * 3 / 10} field={at.X + at.Width / 2},{at.Y + at.Height * 7 / 10} "
                + $"choice={at.X + at.Width / 2},{at.Y + at.Height * 17 / 20} "
                + $"browser={page.BrowserProcessId} runtime={env.BrowserVersionString}");
            new Thread(Commands) { IsBackground = true }.Start();
        };
        page.NavigateToString(Html);
    }

    void Commands()
    {
        while (Console.In.ReadLine() is string line)
        {
            var words = line.Split(' ');
            BeginInvoke(async () =>
            {
                switch (words[0])
                {
                    case "front":
                        Activate();
                        SetForegroundWindow(Handle);
                        if (visual != null) visual.TakeFocus(); else windowed.Focus();
                        await page.ExecuteScriptAsync("f.focus()");
                        break;
                    case "behind": SetForegroundWindow((IntPtr)long.Parse(words[1])); break;
                    case "button": await page.ExecuteScriptAsync("b.focus()"); break;
                }
                Program.Say("did: " + line);
            });
        }
    }

    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
}

// The page drawn into this control by DirectComposition. The app passes the
// mouse, the focus and UI Automation on itself, as Microsoft's page says.
class VisualHost : Control
{
    CoreWebView2CompositionController controller;
    IDCompositionDevice device;
    IDCompositionTarget target;
    IDCompositionVisual root;

    public VisualHost() { SetStyle(ControlStyles.Selectable | ControlStyles.UserPaint | ControlStyles.Opaque, true); TabStop = true; }

    public async Task<CoreWebView2> Start(CoreWebView2Environment env)
    {
        controller = await env.CreateCoreWebView2CompositionControllerAsync(Handle);
        var id = typeof(IDCompositionDevice).GUID;
        DCompositionCreateDevice(IntPtr.Zero, ref id, out device);
        device.CreateTargetForHwnd(Handle, true, out target);
        device.CreateVisual(out root);
        target.SetRoot(root);
        controller.RootVisualTarget = root;
        controller.Bounds = ClientRectangle;
        controller.IsVisible = true;
        device.Commit();
        return controller.CoreWebView2;
    }

    public void TakeFocus() { Focus(); controller.MoveFocus(CoreWebView2MoveFocusReason.Programmatic); }

    protected override void OnGotFocus(EventArgs e)
    {
        base.OnGotFocus(e);
        controller?.MoveFocus(CoreWebView2MoveFocusReason.Programmatic);
    }

    protected override void WndProc(ref Message m)
    {
        const int WM_GETOBJECT = 0x3D, WM_MOUSEFIRST = 0x200, WM_LBUTTONDOWN = 0x201, WM_MOUSEWHEEL = 0x20A, WM_MOUSELAST = 0x20E;
        if (controller != null && m.Msg == WM_GETOBJECT && (int)(long)m.LParam == -25)
        {
            try
            {
                var provider = PageProvider();
                m.Result = UiaReturnRawElementProvider(m.HWnd, m.WParam, m.LParam, provider);
                Marshal.Release(provider);
                return;
            }
            catch (Exception e) { Program.Say("note: no UI Automation provider: " + e.ToString().ReplaceLineEndings(" ")); }
        }
        if (controller != null && m.Msg >= WM_MOUSEFIRST && m.Msg <= WM_MOUSELAST)
        {
            var at = new Point((short)(long)m.LParam, (short)((long)m.LParam >> 16));
            var wheel = m.Msg == WM_MOUSEWHEEL || m.Msg == WM_MOUSELAST;
            if (wheel) at = PointToClient(at);
            if (m.Msg == WM_LBUTTONDOWN) Focus();
            controller.SendMouseInput((CoreWebView2MouseEventKind)m.Msg,
                (CoreWebView2MouseEventVirtualKeys)((long)m.WParam & 0xFFFF),
                wheel ? unchecked((uint)(short)((long)m.WParam >> 16)) : 0, at);
            return;
        }
        base.WndProc(ref m);
    }

    // The page's UI Automation provider. The .NET package has no name for it
    // (ICoreWebView2CompositionController2::get_AutomationProvider, the 12th
    // method in WebView2.h), so the COM object behind it is asked.
    IntPtr PageProvider()
    {
        var raw = typeof(CoreWebView2CompositionController)
            .GetProperty("_nativeICoreWebView2CompositionController2", BindingFlags.Instance | BindingFlags.NonPublic)
            .GetValue(controller);
        var unknown = Marshal.GetIUnknownForObject(raw);
        var second = Ask(unknown, "0b6a3d24-49cb-4806-ba20-b5e0734a7b26");
        var method = Marshal.ReadIntPtr(Marshal.ReadIntPtr(second), 11 * IntPtr.Size);
        Marshal.ThrowExceptionForHR(Marshal.GetDelegateForFunctionPointer<GetProvider>(method)(second, out unknown));
        Marshal.Release(second);
        return Ask(unknown, "d6dd68d1-86fd-4332-8666-9abedea2d24c"); // IRawElementProviderSimple
    }

    // Trades one interface pointer for another of the same object.
    static IntPtr Ask(IntPtr unknown, string iid)
    {
        var id = new Guid(iid);
        var answer = Marshal.QueryInterface(unknown, in id, out var other);
        Marshal.Release(unknown);
        Marshal.ThrowExceptionForHR(answer);
        return other;
    }

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    delegate int GetProvider(IntPtr self, out IntPtr provider);

    [DllImport("dcomp.dll", PreserveSig = false)]
    static extern void DCompositionCreateDevice(IntPtr dxgi, ref Guid iid, out IDCompositionDevice device);
    [DllImport("UIAutomationCore.dll")]
    static extern IntPtr UiaReturnRawElementProvider(IntPtr hwnd, IntPtr w, IntPtr l, IntPtr provider);

    [ComImport, Guid("C37EA93A-E7AA-450D-B16F-9746CB0407F3"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDCompositionDevice
    {
        void Commit();
        void WaitForCommitCompletion();
        void GetFrameStatistics(IntPtr statistics);
        void CreateTargetForHwnd(IntPtr hwnd, [MarshalAs(UnmanagedType.Bool)] bool topmost, out IDCompositionTarget target);
        void CreateVisual(out IDCompositionVisual visual);
    }

    [ComImport, Guid("EACDD04C-117E-4E17-88F4-D1B12B0E3D89"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDCompositionTarget { void SetRoot(IDCompositionVisual visual); }

    [ComImport, Guid("4D93059D-097B-4651-9A60-F0F25116E2F3"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IDCompositionVisual { }
}
