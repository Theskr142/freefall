using System; using System.ComponentModel; using System.Drawing; using System.IO; using System.Windows.Forms;
// An ordinary business form in Windows Forms: boxes tied to a record, boxes with a pattern, a date box, a Save button that writes down what the program has.
public class Person : INotifyPropertyChanged { string name = "", contact = ""; public event PropertyChangedEventHandler PropertyChanged;
  void Tell(string p) { if (PropertyChanged != null) PropertyChanged(this, new PropertyChangedEventArgs(p)); }
  public string Name { get { return name; } set { name = value; Tell("Name"); } } public string Contact { get { return contact; } set { contact = value; Tell("Contact"); } } }
public static class P { static string L; static void Log(string s) { File.AppendAllText(L, s + "\r\n"); }
  static int y = 20; static Form f;
  static T Row<T>(string name, T c) where T : Control { f.Controls.Add(new Label { Text = name, AutoSize = false, Bounds = new Rectangle(20, y, 110, 24) }); c.Bounds = new Rectangle(140, y, 200, 24); c.AccessibleName = name; f.Controls.Add(c); y += 40;
    c.Leave += delegate { Log("(left " + name + ")"); }; return c; }
  [STAThread] public static void Main(string[] a) { L = a[0]; f = new Form { Text = "Customer record", ClientSize = new Size(480, 420), StartPosition = FormStartPosition.CenterScreen };
    var one = new Person(); var two = new Person(); var src = new BindingSource { DataSource = two };
    var number = Row("Number", new TextBox { Text = "1001" });
    var name = Row("Customer", new TextBox()); name.DataBindings.Add("Text", one, "Name");
    var contact = Row("Contact", new TextBox()); contact.DataBindings.Add("Text", src, "Contact");
    var phone = Row("Phone", new MaskedTextBox { Mask = "000-0000" });
    var birthday = Row("Birthday", new MaskedTextBox { Mask = "00/00/0000" });
    var postcode = Row("Postcode", new TextBox { MaxLength = 5 }); postcode.KeyPress += delegate(object o, KeyPressEventArgs e) { e.Handled = !char.IsControl(e.KeyChar) && !char.IsDigit(e.KeyChar); };
    var visit = Row("Visit", new DateTimePicker { Format = DateTimePickerFormat.Custom, CustomFormat = "MM/dd/yyyy", Value = new DateTime(2026, 1, 5) });
    var save = new Button { Text = "Save", Bounds = new Rectangle(140, y + 10, 100, 30) }; f.Controls.Add(save);
    var said = new Label { Text = "Not saved", AutoSize = false, Bounds = new Rectangle(250, y + 14, 200, 24) }; f.Controls.Add(said);
    save.Click += delegate { src.EndEdit(); Log("SAVED Customer=" + one.Name + ";Contact=" + two.Contact + ";Phone=" + phone.Text + ";Birthday=" + birthday.Text + ";Postcode=" + postcode.Text + ";Visit=" + visit.Value.ToString("yyyy-MM-dd") + ";"); said.Text = "Saved"; };
    f.Shown += delegate { number.Focus(); Log("ready"); };
    Application.Run(f); } }
