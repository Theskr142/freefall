# A Windows Forms window with three text boxes: Name, City and Note, an editor
# that takes the Tab key itself. It prints what is in a box when that changes,
# a Tab as "|".
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Write-Out($text) { [Console]::Out.WriteLine($text); [Console]::Out.Flush() }
$form = New-Object Windows.Forms.Form -Property @{ Text = 'Boxes'; StartPosition = 'Manual' }
$form.SetBounds(620, 120, 360, 220)
$y = 10
foreach ($name in 'Name', 'City', 'Note') {
    $box = New-Object Windows.Forms.TextBox -Property @{ Name = $name; AccessibleName = $name }
    $box.SetBounds(10, $y, 300, 26)
    if ($name -eq 'Note') {
        $box.Multiline = $true
        $box.AcceptsTab = $true
        $box.Height = 60
    }
    $box.Add_TextChanged({ Write-Out "$($this.Name) $($this.Text.Replace("`t", '|'))" })
    $form.Controls.Add($box)
    $y += 36
}
$form.Add_Shown({ $form.Activate(); Write-Out "ready pid=$PID" })
[void] $form.ShowDialog()
