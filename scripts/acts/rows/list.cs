using System; using System.Collections.ObjectModel; using System.IO; using System.Windows; using System.Windows.Controls; using System.Windows.Markup; using System.Windows.Threading;
// A list made from data, with the same button in every row, as WPF programs have it. What is removed is written down.
public static class P { [STAThread] public static void Main(string[] a) { Action<string> log = s => File.AppendAllText(a[0], s + "\r\n");
    var w = (Window)XamlReader.Parse("<Window xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Title='Row list' Width='560' Height='460' WindowStartupLocation='CenterScreen'><ItemsControl Margin='20'><ItemsControl.ItemTemplate><DataTemplate><DockPanel Height='44'><Button DockPanel.Dock='Right' Width='110' Height='30' Content='Remove'/><TextBlock Text='{Binding}' FontSize='16' VerticalAlignment='Center'/></DockPanel></DataTemplate></ItemsControl.ItemTemplate></ItemsControl></Window>");
    var list = new ObservableCollection<string>(a[1].Split(',')); var c = (ItemsControl)w.Content; c.ItemsSource = list;
    c.AddHandler(Button.ClickEvent, new RoutedEventHandler((o, e) => { var n = (string)((FrameworkElement)e.OriginalSource).DataContext; log("REMOVED " + n); list.Remove(n); }));
    var t = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(100) }; t.Tick += delegate { if (a[1][0] == 'M' && File.Exists("C:\\n\\arrive")) { File.Delete("C:\\n\\arrive"); list.Insert(0, "Eggs"); log("ADDED Eggs on top"); } }; t.Start();
    w.ContentRendered += delegate { log("ready"); }; new Application().Run(w); } }
