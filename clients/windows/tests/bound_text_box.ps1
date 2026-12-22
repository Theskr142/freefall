# A window with a text box bound to the program's own value, "old", and a Save
# button that prints that value: "saved VALUE". Made with WPF or Windows Forms;
# both take the text over from the box when the box loses the focus.
param([ValidateSet('wpf', 'forms')] [string] $kind)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition 'public class Person { public string Name { get; set; } }'
$person = New-Object Person
$person.Name = 'old'
function Write-Out($text) { [Console]::Out.WriteLine($text); [Console]::Out.Flush() }
if ($kind -eq 'wpf') {
    Add-Type -AssemblyName PresentationFramework
    $window = [Windows.Markup.XamlReader]::Parse(@'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" Title="Bound" Left="620" Top="120"
        Width="360" Height="200" WindowStartupLocation="Manual">
  <StackPanel>
    <TextBox Text="{Binding Name}" Margin="10" Height="26" />
    <Button Content="Save" Margin="10" Height="30" />
  </StackPanel>
</Window>
'@)
    $window.DataContext = $person
    $window.Content.Children[1].Add_Click({ Write-Out "saved $($person.Name)" })
    $window.Add_ContentRendered({ Write-Out "ready pid=$PID" })
    [void] $window.ShowDialog()
} else {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $form = New-Object Windows.Forms.Form -Property @{ Text = 'Bound'; StartPosition = 'Manual' }
    $form.SetBounds(620, 120, 360, 200)
    $box = New-Object Windows.Forms.TextBox
    $box.SetBounds(10, 10, 300, 26)
    [void] $box.DataBindings.Add('Text', $person, 'Name')
    $save = New-Object Windows.Forms.Button -Property @{ Text = 'Save' }
    $save.SetBounds(10, 60, 120, 30)
    $save.Add_Click({ Write-Out "saved $($person.Name)" })
    $form.Controls.AddRange(@($box, $save))
    $form.Add_Shown({ Write-Out "ready pid=$PID" })
    [void] $form.ShowDialog()
}
