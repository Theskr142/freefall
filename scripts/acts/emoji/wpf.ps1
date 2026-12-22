param($o) Add-Type -AssemblyName PresentationFramework
$w=New-Object Windows.Window; $w.Title='FFT wpf'; $w.Left=20; $w.Top=20; $w.Width=500; $w.Height=300; $t=New-Object Windows.Controls.TextBox; $t.AcceptsReturn=$true; $w.Content=$t
$t.Add_TextChanged({ [IO.File]::WriteAllText($o,$t.Text,[Text.UTF8Encoding]::new($false)) }); $w.Add_ContentRendered({ $null=$t.Focus() }); $null=$w.ShowDialog()
