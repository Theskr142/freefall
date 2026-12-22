using System; using System.Drawing; using System.IO; using System.Windows.Forms;
// A small window like a mail or chat program. Return in a box does something of its own, and it is written down which box got it.
public static class P { static string L; static void Log(string s) { File.AppendAllText(L, s + "\r\n"); }
  static void Watch(Control c, string name) { c.AccessibleName = name;
    c.KeyDown += delegate(object o, KeyEventArgs e) { if (e.KeyCode == Keys.Return) { Log(name + " RETURN: " + c.Text); e.SuppressKeyPress = true; } };
    c.TextChanged += delegate { Log(name + " = " + c.Text); }; c.GotFocus += delegate { Log("(focus " + name + ")"); }; }
  [STAThread] public static void Main(string[] a) { L = a[0]; var f = new Form { Text = "Box notes", ClientSize = new Size(560, 400), StartPosition = FormStartPosition.CenterScreen };
    var message = new TextBox { Multiline = true, Bounds = new Rectangle(20, 20, 250, 60), Text = "Hi Anna, about the" }; Watch(message, "Message");
    var list = new ListBox { Bounds = new Rectangle(290, 20, 250, 60) }; list.Items.AddRange(new object[] { "Anna", "Bob", "Carl" }); list.SelectedIndex = 0; Watch(list, "People");
    var search = new TextBox { Bounds = new Rectangle(20, 110, 250, 24), Text = a.Length > 2 ? a[2].Replace("_", " ") : "" }; Watch(search, "Search");
    var folder = new ComboBox { Bounds = new Rectangle(290, 110, 250, 24) }; folder.Items.AddRange(new object[] { "Bills", "Taxes", "Photos" }); Watch(folder, "Folder");
    var chat = new TextBox { Multiline = true, Bounds = new Rectangle(20, 160, 250, 60) }; Watch(chat, "Chat");
    var name = new TextBox { Bounds = new Rectangle(20, 250, 250, 24) }; Watch(name, "First name");
    var city = new TextBox { Bounds = new Rectangle(20, 290, 250, 24) }; Watch(city, "City");
    f.Controls.AddRange(new Control[] { message, list, search, folder, chat, name, city });
    f.Shown += delegate { if (a[1] == "list") list.Focus(); else { message.Focus(); message.SelectionStart = message.TextLength; } Log("ready"); };
    Application.Run(f); } }
