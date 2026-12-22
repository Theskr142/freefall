using System; using System.IO; using System.Windows; using System.Windows.Automation; using System.Windows.Controls; using System.Windows.Data;
// The same kind of form in WPF, with the usual binding and a date box. Save writes down what the program has.
public class Person { public string Name { get; set; } public DateTime? Start { get; set; } }
public static class P { static string L; static void Log(string s) { File.AppendAllText(L, s + "\r\n"); }
  static StackPanel all = new StackPanel { Margin = new Thickness(20) };
  static T Row<T>(string name, T c) where T : Control { var r = new DockPanel { Height = 40 }; var t = new TextBlock { Text = name, Width = 110, VerticalAlignment = VerticalAlignment.Center }; r.Children.Add(t); c.Width = 220; c.Height = 26; c.HorizontalAlignment = HorizontalAlignment.Left; AutomationProperties.SetName(c, name); r.Children.Add(c); all.Children.Add(r);
    c.LostFocus += delegate { Log("(left " + name + ")"); }; return c; }
  [STAThread] public static void Main(string[] a) { L = a[0]; var one = new Person { Name = "" }; all.DataContext = one;
    var number = Row("Number", new TextBox { Text = "1001" });
    var name = Row("Customer", new TextBox()); name.SetBinding(TextBox.TextProperty, new Binding("Name"));
    var start = Row("Start", new DatePicker { DisplayDate = new DateTime(2026, 12, 1) }); start.SetBinding(DatePicker.SelectedDateProperty, new Binding("Start") { Mode = BindingMode.TwoWay });
    var save = new Button { Content = "Save", Width = 100, Height = 30, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(110, 20, 0, 0) }; all.Children.Add(save);
    var said = new TextBlock { Text = "Not saved", Margin = new Thickness(110, 10, 0, 0) }; all.Children.Add(said);
    save.Click += delegate { Log("SAVED Customer=" + one.Name + ";Start=" + (one.Start.HasValue ? one.Start.Value.ToString("yyyy-MM-dd") : "none") + ";"); said.Text = "Saved"; };
    var w = new Window { Title = "Customer record", Width = 480, Height = 420, WindowStartupLocation = WindowStartupLocation.CenterScreen, Content = all };
    w.ContentRendered += delegate { number.Focus(); Log("ready"); };
    new Application().Run(w); } }
