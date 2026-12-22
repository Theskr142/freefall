# A WPF window with a drop-down list of three countries. It prints "ready pid=N",
# "chose NAME" when the choice changes and "closed" when the list closes.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework
function Write-Out($text) { [Console]::Out.WriteLine($text); [Console]::Out.Flush() }
$window = [Windows.Markup.XamlReader]::Parse(@'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" Title="Address" Left="620" Top="120"
        Width="360" Height="240" WindowStartupLocation="Manual">
  <ComboBox AutomationProperties.Name="Country" SelectedIndex="0" Margin="10" Height="26" VerticalAlignment="Top">
    <ComboBoxItem>France</ComboBoxItem>
    <ComboBoxItem>Japan</ComboBoxItem>
    <ComboBoxItem>Peru</ComboBoxItem>
  </ComboBox>
</Window>
'@)
$list = $window.Content
$list.Add_SelectionChanged({ Write-Out "chose $($list.SelectedItem.Content)" })
$list.Add_DropDownClosed({ Write-Out 'closed' })
$window.Add_ContentRendered({ Write-Out "ready pid=$PID" })
[void] $window.ShowDialog()
