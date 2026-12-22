# A line with emoji typed in the background, ten times into one window, by the real client code: one fork branch and the maintainer's main.
# Our own text, our own windows and a page on this machine. Ends red when the new typing loses one emoji.
param([string]$Which='rc')
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only' }
$ErrorActionPreference='Continue'; $d='C:\p'; $n='C:\n'; New-Item -ItemType Directory $n,$n\fx -Force | Out-Null; $src="$($PWD.Path)"
$new=@{ rc='bc1dabd7d72d8479f501e7132b879fa101cd2236'; main='40b404090c577bba41843c78df7928aa6a218181' }[$Which]
function Build($v,$sha){ $r="C:\s-$v"; git clone -q --config core.autocrlf=false $src $r; git -C $r checkout -q $sha; if($LASTEXITCODE){ "RESULT $v is not here"; return }
  $env:CARGO_TARGET_DIR="C:\t-$v"; New-Item -ItemType Directory "$r\clients\windows\examples" -Force | Out-Null; $code=Get-Content C:\p\dp7.rs -Raw
  if(Select-String -Path "$r\clients\windows\src\win\input.rs" -Pattern 'pub fn new\(target' -Quiet){ $code=$code.Replace('WinInput::default()','WinInput::new(Some(target))') }
  [IO.File]::WriteAllText("$r\clients\windows\examples\dp7.rs",$code)
  if($v -eq 'raw'){ $f="$r\clients\windows\src\win\input.rs"; $c=[IO.File]::ReadAllText($f); if(-not $c.Contains('if emoji && !front &&')){ "RESULT raw: line not found" }; [IO.File]::WriteAllText($f,$c.Replace('if emoji && !front &&','if emoji && !front && false &&')) }
  cargo build --locked --manifest-path "$r\clients\Cargo.toml" -p freefall-windows --example dp7 2>&1 | Select-Object -Last 3
  Copy-Item "C:\t-$v\debug\examples\dp7.exe" "$n\$v.exe" -Force; "RESULT built $v $(git -C $r rev-parse --short HEAD) $((Get-FileHash "$n\$v.exe").Hash.Substring(0,8))" }
Build new $new
Build main 67d375713405aab12cea4bc5eadab121d822af71
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:$n\app.exe $d\app.cs
python -m pip install --disable-pip-version-check -q PySide6-Essentials 2>&1 | Select-Object -Last 1
Add-Type -Path $d\w.cs
Start-Process pythonw "`"$d\web.py`""
'user_pref("browser.aboutwelcome.enabled", false);','user_pref("browser.shell.checkDefaultBrowser", false);','user_pref("datareporting.policy.dataSubmissionEnabled", false);','user_pref("browser.startup.homepage_override.mstone", "ignore");','user_pref("termsofuse.bypassNotification", true);','user_pref("browser.sessionstore.resume_from_crash", false);' | Set-Content "$n\fx\user.js"
$fx='C:\Program Files\Mozilla Firefox\firefox.exe'
$face=[char]::ConvertFromUtf32(0x1f60a); $thumb=[char]::ConvertFromUtf32(0x1f44d)+[char]::ConvertFromUtf32(0x1f3fd)
$line="Hi $face see $thumb ok "; $times=10
function Show($t){ -join ("$t".ToCharArray() | Select-Object -First 90 | ForEach-Object { if([int]$_ -gt 126 -or [int]$_ -lt 32){ '\u{0:x4}' -f [int]$_ } else { $_ } }) }
function Wait-Win($title,$s=25){ for($i=0;$i -lt $s*10;$i++){ $h=[W]::Find('',$title); if($h -ne [IntPtr]::Zero){ return $h }; Start-Sleep -Milliseconds 100 }; [IntPtr]::Zero }
function Many($t,$part){ ("$t".Split([string[]]@($part),[StringSplitOptions]::None)).Count-1 }
$out={ try { [IO.File]::ReadAllText("$n\out.txt") } catch { '' } }; $tit={ param($h) [W]::Title($h) }
$count=@{}
"RESULT os $([Environment]::OSVersion.Version) firefox $((Get-Item $fx).VersionInfo.ProductVersion) line $(Show $line), $times times into each window"
Start-Process notepad.exe; $note=Wait-Win 'Notepad'; [W]::Move($note,620,400,390,330)
function Case($name,$title,$start,$read,$rounds){
  $qt=$name -like 'Qt*'; $plan=@(1..$rounds | ForEach-Object { 'new' }); $k=0
  foreach($v in $plan){ $k++; $busy=$v -eq 'new' -and $k % 2 -eq 0; $behind=$k % 4 -ge 2; if($v -ne 'new'){ $behind=$k -gt $rounds+1 }; $load=@()
    [IO.File]::WriteAllText("$n\out.txt",''); & $start | Out-Null; $h=Wait-Win $title
    if($h -eq [IntPtr]::Zero){ "RESULT $name | $v | no window"; continue }
    Start-Sleep -Milliseconds 2500; $h=Wait-Win $title; $f=[W]::Front($h); Start-Sleep -Milliseconds 400; $spot=[W]::Spot($h); if($behind){ $null=[W]::Front($note) }
    if($busy){ $load=1..8 | ForEach-Object { Start-Process pythonw '-c "while 1: pass"' -PassThru }; Start-Sleep -Milliseconds 500 }
    $said=(& "$n\$v.exe" ([W]::Pid($h)) $spot "~400" @(1..$times | ForEach-Object { $line }) 2>&1) -join ' '; $load | Stop-Process -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 1500
    $got="$(& $read $h)"; $page=$got -like 'FX area *'; $text=$got; $rest=''
    if($page){ $m=[regex]::Match($got,'^FX area (READY )?"(.*?)" \| (.*)$'); $text=$m.Groups[2].Value; $rest=$m.Groups[3].Value }
    $whole=Many $text $line; $want=$line*$times; $same=$text -ceq $want; if($whole -eq $times -and -not $same){ $whole=-1 } # all lines there, but something more too
    $half='[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]'; $cut=[regex]::Matches($text,$half).Count; $cutrest=[regex]::Matches($rest,$half).Count
    if($qt -and $behind -and $v -eq 'new'){ $no=Many $said 'emoji_only_in_front'; $whole=0; if($got -eq '' -and $no -eq $times){ $whole=$times; $got='refused, nothing typed' } }
    if(-not $count["$name | $v"]){ $count["$name | $v"]=@(0,0) }; $count["$name | $v"][0]+=$whole; $count["$name | $v"][1]+=$times
    "RESULT $name | $v | $(if($busy){'busy PC'}else{'idle PC'}), $(if($behind){'behind Notepad'}else{'in front'})$(if(-not $f){' (NOT REACHED)'}) | right $whole of $times, text exact $same, half signs in the text $cut$(if($page){", behind it $cutrest, title $($got.Length) letters, ends $(Show $got.Substring([Math]::Max(0,$got.Length-14)))"})$(if($whole -ne $times){' | '+(Show $got)}) | $($said.Substring(0,[Math]::Min(60,$said.Length)))"
    Stop-Process -Id ([W]::Pid($h)) -Force -ErrorAction SilentlyContinue; Stop-Process -Name firefox,msedge -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 900 } }
Case 'Firefox' 'FX area' { Start-Process $fx "-no-remote -profile $n\fx http://127.0.0.1:8913/#area" } $tit 12
Case 'Qt' 'FFT qt' { Start-Process pythonw "`"$d\qtapp.py`" $n\out.txt" } $out 2
Case 'Qt one line' 'FFT qt' { Start-Process pythonw "`"$d\qtapp.py`" $n\out.txt one" } $out 2
Case 'Edge' 'FX area' { Start-Process msedge.exe "--user-data-dir=$n\edge --no-first-run --no-default-browser-check --disable-sync --new-window http://127.0.0.1:8913/#area" } $tit 4
Case 'WPF' 'FFT wpf' { Start-Process powershell "-NoProfile -STA -WindowStyle Hidden -File `"$d\wpf.ps1`" $n\out.txt" -WindowStyle Hidden } $out 1
Case 'Windows Forms' 'FFT work' { Start-Process $n\app.exe -ArgumentList 'work',"$n\out.txt",'1' } $out 1
$count.Keys | Sort-Object | ForEach-Object { "RESULT SUM $_`: right $($count[$_][0]) of $($count[$_][1])" }
$bad=$count.Keys | Where-Object { $_ -like '* | new' -and $count[$_][0] -ne $count[$_][1] }; $all=($count.Keys | Where-Object { $_ -like '* | new' }).Count
"RESULT emoji: $(if($all -eq 6 -and -not $bad){'all right'}else{'NOT all right: '+($bad -join ', ')})"; exit $(if($all -eq 6 -and -not $bad){0}else{1})
