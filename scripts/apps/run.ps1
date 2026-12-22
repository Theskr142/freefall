if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only: it opens windows and presses keys' }
$ErrorActionPreference='Continue'; $d='C:\p'; $n='C:\n'; New-Item -ItemType Directory $n,$n\fx,$n\x -Force | Out-Null
$src="$($PWD.Path)"; 
function Build($root,$v,$new){ $env:CARGO_TARGET_DIR="C:\t-$v"; New-Item -ItemType Directory "$root\clients\windows\examples" -Force | Out-Null; (Get-Content $d\dp8.rs -Raw).Replace('NEW',$new) | Set-Content "$root\clients\windows\examples\dp8.rs"
  cargo build --locked --manifest-path "$root\clients\Cargo.toml" -p freefall-windows --example dp8 2>&1 | Select-Object -Last 3; Copy-Item "C:\t-$v\debug\examples\dp8.exe" "$n\$v.exe" -Force; "RESULT built $v $((Get-FileHash "$n\$v.exe").Hash.Substring(0,8))" }
$new_input='let mut input = win::input::WinInput::new(Some(target));'
Build $src base $new_input
python -c "import lzma;open('../p.patch','wb').write(lzma.open(r'C:\p\p.xz').read())"
git config core.autocrlf false; git rm -rq --cached .; git reset -q --hard; git apply --exclude=clients/windows/examples/dp8.rs ../p.patch; if($LASTEXITCODE){ 'RESULT PATCH FAILED'; exit 1 }; git diff --stat | Select-Object -Last 1
Build $src next $new_input
foreach($c in 'notepadplusplus','libreoffice-fresh','emacs'){ choco install $c -y --no-progress 2>&1 | Select-Object -Last 2 }
python -m pip install --disable-pip-version-check -q PySide6-Essentials 2>&1 | Select-Object -Last 1
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:$n\app.exe $d\app.cs | Out-Null
Add-Type -Path $d\w.cs; Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$A=[Windows.Automation.AutomationElement]; $T=[Windows.Automation.TreeScope]::Descendants; $CT=[Windows.Automation.ControlType]
function PC($p,$v){ New-Object Windows.Automation.PropertyCondition $p,$v }
function El($h,$type,$name){ for($i=0;$i -lt 10;$i++){ foreach($e in $A::FromHandle($h).FindAll($T,(PC ($A::ControlTypeProperty) $type))){ if($e.Current.Name -like $name -and $e.Current.BoundingRectangle.Width -gt 5){ return $e } }; Start-Sleep 1 } }
function Read-El($e){ try { $e.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value } catch { try { $e.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern).DocumentRange.GetText(200) } catch { 'cannot read' } } }
function Wait-Win($cls,$title,$s=25){ for($i=0;$i -lt $s*10;$i++){ $h=[W]::Find($cls,$title); if($h -ne [IntPtr]::Zero){ return $h }; Start-Sleep -Milliseconds 100 }; [IntPtr]::Zero }
Start-Process $n\app.exe -ArgumentList 'cover',"$n\cover.txt"; $cover=Wait-Win '' 'FFT cover'
"RESULT os $([Environment]::OSVersion.Version)"
# The box has the keyboard, as when a person was in it. behind: then they go on in another window.
function Case($name,$start,$cls,$title,$box,$text,$read,$end){
  foreach($mode in 'behind type','behind click, then type'){ foreach($v in 'base','next'){ for($k=0;$k -lt 2;$k++){
    try { [IO.File]::WriteAllText("$n\out.txt",''); & $start | Out-Null; $h=Wait-Win $cls $title; if($h -eq [IntPtr]::Zero){ "RESULT $name | no window"; & $end | Out-Null; return }
      $f=[W]::Front($h); Start-Sleep -Milliseconds 1800; $f=[W]::Front($h); $e=$null
      if($box){ $e=& $box $h; if(-not $e){ "RESULT $name | box not found"; & $end $h | Out-Null; return }; $r=$e.Current.BoundingRectangle } else { $r=$A::FromHandle($h).Current.BoundingRectangle }
      $x=[int]($r.X+[Math]::Min($r.Width/2,200)); $y=[int]($r.Y+$r.Height/2); if(-not $box){ $y=[int]$r.Y+190 }; [W]::Mouse($x,$y,'click'); Start-Sleep -Milliseconds 700
      if($mode -like 'behind*'){ $f=[W]::Front($cover); Start-Sleep -Milliseconds 400 }
      $steps=@(); if($mode -like '*click+*'){ $steps+="@$x,$y",'~300' }; $steps+=$text; $p2=[W]::Pid2($h); $was=''
      if($mode -like '*then*'){ $was=(& "$n\$v.exe" $p2 "@$x,$y") -join ' '; Start-Sleep -Milliseconds 500 }; if($mode -notlike '*+*'){ "GUI $name | $mode | $was | $([W]::Gui($h))" }
      $said=(& "$n\$v.exe" ([W]::Pid2($h)) @steps) -join ' '; Start-Sleep -Milliseconds 1500
      $back=if($mode -like 'behind*' -and -not [W]::IsFront($cover)){' CAME TO FRONT'}
      "RESULT $name | $mode$(if(-not $f){' (no front)'}) | $v | $(((& $read $h $e) -join ';') -replace "`r?`n|`r",'\n' -replace ' . Mozilla Firefox.*| - Profile 1.*','') | $said$back"
    } catch { "RESULT $name | $mode | $v | failed: $_" }
    & $end $h | Out-Null; Start-Sleep -Milliseconds 700 } } } }
function Stop-All($p){ { Stop-Process -Name $p -Force -ErrorAction SilentlyContinue }.GetNewClosure() }
$out={ Get-Content "$n\out.txt" -Raw }; $val={ param($h,$e) Read-El $e }; $tit={ param($h) [W]::Title($h) }
$copy={ param($h) Set-Clipboard '-'; $f=[W]::Front($h); [W]::Press(0x11,0x41); [W]::Press(0x11,0x43); Get-Clipboard -Raw }
$cmd={ Remove-Item "$n\o" -ErrorAction SilentlyContinue }; $o={ if(Test-Path "$n\o"){ Get-Content "$n\o" -Raw } else { 'nothing' } }
Case 'Notepad' { Start-Process notepad.exe } 'Notepad' '' $null 'one line' { param($h) [W]::ChildText($h,'Edit') } (Stop-All 'notepad')
Case 'Qt box' { Start-Process pythonw "$d\qtapp.py $n\out.txt" } '' 'FFT qt' $null 'abba' $out { param($h) Stop-Process -Id ([W]::Pid($h)) -Force }
Case 'Character Map' { Start-Process charmap.exe } '#32770' 'Character Map' { param($h) El $h $CT::Edit '*' } 'one line' { param($h) foreach($c in 'RICHEDIT50W','RichEdit20W','RichEdit20A'){ [W]::ChildText($h,$c) } } (Stop-All 'charmap')
Case 'Console' { & $cmd; Start-Process conhost.exe 'cmd.exe /k title FFT cmd' -WorkingDirectory $n } 'ConsoleWindowClass' 'FFT cmd' $null "echo hello>o\n" $o (Stop-All 'cmd')
Case 'Terminal' { & $cmd; Start-Process wt.exe "-d $n cmd.exe /k title FFT wt" } 'CASCADIA_HOSTING_WINDOW_CLASS' '' $null "echo hello>o\n" $o (Stop-All 'WindowsTerminal')
Case 'mintty' { & $cmd; Start-Process 'C:\Program Files\Git\usr\bin\mintty.exe' '-t "FFT mintty" /usr/bin/bash --noprofile --norc' -WorkingDirectory $n } 'mintty' '' $null "echo hello>o\n" $o (Stop-All 'mintty')
Case 'Replace dialog of notepad' { Start-Process notepad.exe; $h=Wait-Win 'Notepad' ''; $f=[W]::Front($h); [W]::Press(0x11,0x48) } '#32770' 'Replace' $null 'one' { param($h) [W]::ChildText($h,'Edit') } (Stop-All 'notepad')
Case 'Notepad++' { Remove-Item "$env:APPDATA\Notepad++" -Recurse -Force -ErrorAction SilentlyContinue; Start-Process 'C:\Program Files\Notepad++\notepad++.exe' '-nosession -multiInst' } 'Notepad++' '' $null 'one line' $copy (Stop-All 'notepad++')
Case 'Emacs' { $out2="$n\out.txt" -replace '\\','/'; Start-Process runemacs "-Q --eval `"(run-with-timer 1 1 (lambda () (write-region nil nil \`"$out2\`" nil 0)))`"" } 'Emacs' '' $null 'one line' $out (Stop-All 'emacs')
Case 'LibreOffice Writer' { Start-Process 'C:\Program Files\LibreOffice\program\soffice.exe' '--norestore --nologo --writer' } 'SALFRAME' '' $null 'one line' $copy (Stop-All 'soffice*')
exit 0
