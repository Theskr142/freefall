using System; using System.IO; using System.Threading; using System.Windows.Forms; using System.Runtime.InteropServices;
public static class App {
  static string Out; static void Save(string s) { for (int i = 0; i < 20; i++) try { File.WriteAllText(Out, s, new System.Text.UTF8Encoding(false)); return; } catch (IOException) { Thread.Sleep(5); } }
  static void Burn(int ms) { var w = System.Diagnostics.Stopwatch.StartNew(); while (w.Elapsed.TotalMilliseconds < ms) { } }
  [STAThread] public static void Main(string[] a) {
    string kind = a[0]; Out = a[1]; int n = a.Length > 2 ? int.Parse(a[2]) : 0; Save("");
    var f = new Form { Text = "FFT " + kind, Width = 500, Height = 400, StartPosition = FormStartPosition.Manual, Left = 20, Top = 20 };
    if (kind == "cover") { f.TopMost = true; f.Width = 300; f.Height = 200; f.Left = 800; f.Top = 550; Application.Run(f); return; }
    var x = new TextBox { Multiline = true, AcceptsReturn = true, AcceptsTab = true, Width = 400, Height = 200, Top = 10, Left = 10 }; f.Controls.Add(x);
    x.TextChanged += delegate { Save(x.Text); };
    f.Shown += delegate { x.Focus(); };
    if (kind == "freeze") { // n ms without an answer once the file "go" is there
      var t = new System.Windows.Forms.Timer { Interval = 20 }; t.Tick += delegate { if (File.Exists(Out + ".go")) { t.Stop(); Thread.Sleep(n); } }; t.Start(); }
    if (kind == "work") // the window thread works n ms of every 10
      new Thread(delegate() { while (true) { try { f.Invoke((Action)delegate { Burn(n); }); } catch { return; } if (n < 10) Thread.Sleep(10 - n); } }) { IsBackground = true }.Start();
    if (kind == "pin") { x.Multiline = false; x.TextChanged += delegate { if (x.Text.Length == 4) f.Close(); }; }
    if (kind == "pinbox") { x.TabStop = false; f.Shown += delegate { // a second window that closes itself on the 4th digit
      var d = new Form { Text = "FFT code", Owner = f, Left = 60, Top = 60, StartPosition = FormStartPosition.Manual }; var c = new TextBox { Width = 100 }; d.Controls.Add(c);
      c.TextChanged += delegate { if (c.Text.Length == 4) { x.Text = "code " + c.Text + " "; x.SelectionStart = 99; d.Close(); x.Focus(); } }; d.Show(); c.Focus(); }; }
    if (kind == "save") f.Shown += delegate { f.BeginInvoke((Action)delegate { var d = new SaveFileDialog { InitialDirectory = Path.GetDirectoryName(Out), FileName = "", AddExtension = false };
      var r = d.ShowDialog(f); x.Text = r + " " + Path.GetFileName(d.FileName) + " | "; x.SelectionStart = 999; x.Focus(); }); };
    Application.Run(f); }
}
