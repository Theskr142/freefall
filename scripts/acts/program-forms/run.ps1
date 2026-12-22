# Everyday requests in our own two small business forms: fill in a box and save. Made-up names, a scripted planner; nothing leaves the runner.
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only' }
$ErrorActionPreference='Continue'; $env:PYTHONUTF8='1'
$d='C:\p'; $n='C:\n'; $src="$($PWD.Path)"; New-Item -ItemType Directory $n -Force | Out-Null
$versions=[ordered]@{ main='67d375713405aab12cea4bc5eadab121d822af71'; rc='991eeb8a609154c5503efeee2350264da15f584b' }
Add-Type -Path $d\w.cs
$net="$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319"; $wpf="$net\WPF"
& "$net\csc.exe" /nologo /target:winexe /out:$n\otherapp.exe $d\box.cs
& "$net\csc.exe" /nologo /target:winexe /out:$n\progforms.exe $d\forms.cs
& "$net\csc.exe" /nologo /target:winexe "/r:$wpf\PresentationFramework.dll" "/r:$wpf\PresentationCore.dll" "/r:$wpf\WindowsBase.dll" "/r:$net\System.Xaml.dll" /out:$n\progwpf.exe $d\wpf.cs
foreach($x in 'otherapp','progforms','progwpf'){ if(-not (Test-Path "$n\$x.exe")){ "RESULT no $x"; exit 1 } }
$py=(Get-Command python).Source; $port=8930; $brains=@{}; $ports=@{}; $first=@($versions.Keys)[0]
foreach($v in $versions.Keys){ $r="C:\s-$v"; git clone -q --config core.autocrlf=false $src $r; git -C $r checkout -q $versions[$v]; if($LASTEXITCODE){ "RESULT $v is not here"; exit 1 }
  if($v -eq $first){ python -m pip install --disable-pip-version-check -q -e $r 2>&1 | Select-Object -Last 2 }
  $env:CARGO_TARGET_DIR="C:\t-$v"; cargo build --locked --manifest-path "$r\clients\Cargo.toml" -p freefall-windows --bin freefall-windows 2>&1 | Select-Object -Last 2
  if(-not (Test-Path "C:\t-$v\debug\freefall-windows.exe")){ "RESULT no client $v"; exit 1 }; Copy-Item "C:\t-$v\debug\freefall-windows.exe" "$n\ff-$v.exe"; "RESULT built $v $(git -C $r rev-parse --short HEAD) $((Get-FileHash "$n\ff-$v.exe").Hash.Substring(0,8))" }
"RESULT os $([Environment]::OSVersion.Version) culture $((Get-Culture).Name)"
foreach($v in $versions.Keys){ $port++; $ports[$v]=$port; $env:PYTHONPATH="C:\s-$v\src"; New-Item -ItemType Directory "$n\data-$v" -Force | Out-Null
  $brains[$v]=Start-Process $py -ArgumentList "$d\brain.py","$n\data-$v","$n\brain-$v.log","$port" -PassThru -WindowStyle Hidden -RedirectStandardError "$n\brain-$v.err" -RedirectStandardOutput "$n\brain-$v.out"
  for($i=0;$i -lt 60 -and -not (Test-Path "$n\brain-$v.log");$i++){Start-Sleep 1}; Start-Sleep 2; Get-Content "$n\brain-$v.log" | ForEach-Object { "RESULT brain $v $_" }; if(-not (Select-String -Path "$n\brain-$v.log" -SimpleMatch "s-$v" -Quiet)){ "RESULT brain $v runs the wrong files"; exit 1 } }
Remove-Item Env:PYTHONPATH
$sum=[ordered]@{}; $script:no=0
function Shown($file,$s=30){ for($i=0;$i -lt $s*4;$i++){ if((Test-Path $file) -and (Select-String -Path $file -SimpleMatch 'ready' -Quiet)){ return $true }; Start-Sleep -Milliseconds 250 }; $false }
function Cover { $q=Start-Process $n\otherapp.exe "$n\other.log",'message' -PassThru; for($i=0;$i -lt 60 -and -not $q.MainWindowHandle;$i++){ Start-Sleep -Milliseconds 250; $q.Refresh() }; Start-Sleep 1; [W]::Front($q.MainWindowHandle) }
function Stop-Apps { Stop-Process -Name progforms,progwpf,otherapp -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 }
function Try-It($v,$app,$words,$want,$place,$round){
  $script:no++; $task="$words | $app $place $round"; $log="$n\app$($script:no).log"
  $p=Start-Process "$n\$app.exe" $log -PassThru; if(-not (Shown $log)){ "RESULT ===== $v | $task | no window"; Stop-Apps; return }
  Start-Sleep 1; $h=[W]::Find('','Customer record'); $reached=[W]::Front($h); Start-Sleep -Milliseconds 500
  if($place -eq 'behind'){ $reached=Cover }
  $o="$n\o.txt"; Remove-Item $o,"$o.err" -ErrorAction SilentlyContinue; $before=@(Get-Content "$n\brain-$v.log").Count
  $c=Start-Process "$n\ff-$v.exe" -ArgumentList '--brain',"ws://127.0.0.1:$($ports[$v])/v1/session",'--mode','background','--private',$app,'--yes','--seconds','40','--text',"`"$task`"" -PassThru -NoNewWindow -RedirectStandardOutput $o -RedirectStandardError "$o.err"
  $null=$c.Handle; if(-not $c.WaitForExit(60000)){ 'RESULT  still running after 60 s'; $c.Kill() }; Start-Sleep 1
  $has=@(Get-Content $log | Where-Object { $_ -like 'SAVED*' })[-1]; $right="$has".Contains($want)
  "RESULT ===== $v | $task | $(if($right){'RIGHT'}elseif($has){'WRONG'}else{'NOT SAVED'}) | exit $($c.ExitCode)$(if(-not $reached){' (window NOT in front)'}) | $((Get-Content $log | Where-Object { $_ -ne 'ready' }) -join ' ')"
  $k="$v | $app | $words | $place"; if(-not $sum[$k]){ $sum[$k]=@(0,0) }; $sum[$k][1]++; if($right){ $sum[$k][0]++ }
  Get-Content $o,"$o.err" -ErrorAction SilentlyContinue | Where-Object { $_ -match 'ok=|error|say|done' -and $_ -notmatch 'hosted services|consent|not verified|sharing only' } | ForEach-Object { "RESULT  client| $_" }
  Get-Content "$n\brain-$v.log" | Select-Object -Skip $before | ForEach-Object { "RESULT  brain | $_" }
  Stop-Apps }
$anna='Customer Anna, all by number','Customer Anna, click and type, Save by number','Customer Anna, by number, click Save','Customer Anna, click and type, click Save'
$cases=@(); foreach($app in 'progforms','progwpf'){ foreach($t in $anna){ $cases+=,@($app,$t,'Customer=Anna;') } }
$cases+=,@('progforms','Contact Ben, all by number','Contact=Ben;'); $cases+=,@('progforms','Phone 555-0142 by number','Phone=555-0142;'); $cases+=,@('progforms','Phone 555-0142 typed','Phone=555-0142;')
$cases+=,@('progforms','Birthday by number','Birthday=12/24/1990;'); $cases+=,@('progforms','Postcode by number','Postcode=12345;'); $cases+=,@('progforms','Visit by number','Visit=2026-12-24;'); $cases+=,@('progforms','Visit typed','Visit=2026-12-24;')
$cases+=,@('progwpf','Start by number','Start=2026-12-24;'); $cases+=,@('progwpf','Start typed','Start=2026-12-24;'); $cases+=,@('progwpf','Start from the calendar','Start=2026-12-24;')
Try-It $first progforms $anna[0] 'Customer=Anna;' front 0; $sum=[ordered]@{}  # a first start is slow, repeated below
foreach($round in 1..2){ foreach($v in $versions.Keys){ foreach($place in 'front','behind'){ foreach($c in $cases){ Try-It $v $c[0] $c[1] $c[2] $place $round } } } }
$sum.Keys | ForEach-Object { "RESULT SUM $_ | right $($sum[$_][0]) of $($sum[$_][1])" }
foreach($v in $versions.Keys){ Get-Content "$n\brain-$v.err" | Select-Object -Last 8 | ForEach-Object { "RESULT  err $v | $_" }; $brains[$v].Kill() }; exit 0
