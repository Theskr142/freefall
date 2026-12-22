# A list with the same button in every row: does the second press hit the row it was meant for? Our own WPF list, our own page and tabs in Edge, a scripted planner; nothing leaves the runner.
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only' }
$ErrorActionPreference='Continue'; $env:PYTHONUTF8='1'
$d='C:\p'; $src="$($PWD.Path)"; New-Item -ItemType Directory C:\n -Force | Out-Null
$versions=[ordered]@{ main='2d9cb4fbdb7f21f73867c74f2fd1eda94f054d99'; rc='c1282b77b680762da3dc02129d28ece195b75e6f'; new='fb7bff0a31e99b7bb3e42217d74c88838ca592c8' }
Add-Type -Path $d\w.cs
$fw="$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319"
& "$fw\csc.exe" /nologo /target:winexe /out:C:\n\rowlist.exe "/r:$fw\WPF\PresentationFramework.dll" "/r:$fw\WPF\PresentationCore.dll" "/r:$fw\WPF\WindowsBase.dll" "/r:$fw\System.Xaml.dll" $d\list.cs; Copy-Item C:\n\rowlist.exe C:\n\otherapp.exe
$py=(Get-Command python).Source; $port=8920; $brains=@{}; $ports=@{}
foreach($v in $versions.Keys){ $r="C:\s-$v"; git clone -q --config core.autocrlf=false $src $r; git -C $r checkout -q $versions[$v]; if($LASTEXITCODE){ "RESULT $v is not here"; continue }
  if($v -eq 'main'){ python -m pip install --disable-pip-version-check -q -e $r 2>&1 | Select-Object -Last 2 }
  $env:CARGO_TARGET_DIR="C:\t-$v"; cargo build --locked --manifest-path "$r\clients\Cargo.toml" -p freefall-windows --bin freefall-windows 2>&1 | Select-Object -Last 2
  Copy-Item "C:\t-$v\debug\freefall-windows.exe" "C:\n\ff-$v.exe"
  "RESULT built $v $(git -C $r rev-parse --short HEAD) $((Get-FileHash "C:\n\ff-$v.exe").Hash.Substring(0,8))"
  $port++; $ports[$v]=$port; $env:PYTHONPATH="$r\src"; New-Item -ItemType Directory "C:\n\data-$v" -Force | Out-Null
  $brains[$v]=Start-Process $py -ArgumentList "$d\brain.py","C:\n\data-$v","C:\n\brain-$v.log","$port" -PassThru -WindowStyle Hidden -RedirectStandardError "C:\n\brain-$v.err" -RedirectStandardOutput "C:\n\brain-$v.out"
  for($i=0;$i -lt 60 -and -not (Test-Path "C:\n\brain-$v.log");$i++){Start-Sleep 1}; Start-Sleep 2; Get-Content "C:\n\brain-$v.log" | ForEach-Object { "RESULT brain $v $_" }; if(-not (Select-String -Path "C:\n\brain-$v.log" -SimpleMatch "s-$v" -Quiet)){ "RESULT brain $v runs the wrong files"; exit 1 } }
Remove-Item Env:PYTHONPATH
'app','list','other' | ForEach-Object { Set-Content "C:\n\$_.log" 'start' -Encoding ascii }  # one writer each
$web=Start-Process $py -ArgumentList "$d\web.py","C:\n\app.log","$d\page.html" -PassThru -WindowStyle Hidden
$edge='C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'; $sum=[ordered]@{}; $script:no=0
function Wait-Win($title,$s=30){ for($i=0;$i -lt $s*10;$i++){ $h=[W]::Find('',$title); if($h -ne [IntPtr]::Zero){ return $h }; Start-Sleep -Milliseconds 100 }; [IntPtr]::Zero }
function Case($v,$app,$words,$place,$round){
  $script:no++; $task="$words, $app, $place, round $round"; $title=if($app -eq 'rowlist'){ 'Row list' }elseif($words -match 'tabs'){ 'Page Four' }else{ 'Rows' }
  Remove-Item C:\n\arrive -ErrorAction SilentlyContinue; $heard=if($app -eq 'rowlist'){ 'C:\n\list.log' }else{ 'C:\n\app.log' }; $skip=@(Get-Content $heard).Count
  if($app -eq 'rowlist'){ Start-Process C:\n\rowlist.exe 'C:\n\list.log','Milk,Bread,Cheese,Butter,Rice' }
  else { $urls=if($words -match 'tabs'){ 'One','Two','Three','Four','Five' | ForEach-Object { "http://127.0.0.1:8912/#$_" } }elseif($words -match 'flat'){ 'http://127.0.0.1:8912/#flat' }else{ 'http://127.0.0.1:8912/#list' }; if($words -match 'tabs'){ $title='Page' }
    Start-Process $edge (@("--user-data-dir=C:\n\prof-$($script:no)",'--hide-crash-restore-bubble','--no-first-run','--no-default-browser-check','--disable-sync','--start-maximized')+@($urls)) }
  $h=Wait-Win $title; Start-Sleep 5; $reached=[W]::Front($h)
  if($place -eq 'behind'){ $q=Start-Process C:\n\otherapp.exe 'C:\n\other.log','Other,Lines' -PassThru; for($i=0;$i -lt 60 -and -not $q.MainWindowHandle;$i++){ Start-Sleep -Milliseconds 250; $q.Refresh() }; Start-Sleep 1; $reached=[W]::Front($q.MainWindowHandle) }
  $o='C:\n\o.txt'; Remove-Item $o,"$o.err" -ErrorAction SilentlyContinue; $before=@(Get-Content "C:\n\brain-$v.log").Count
  $c=Start-Process "C:\n\ff-$v.exe" -ArgumentList '--brain',"ws://127.0.0.1:$($ports[$v])/v1/session",'--mode','background','--private',$app,'--yes','--seconds','45','--text',"`"$task`"" -PassThru -NoNewWindow -RedirectStandardOutput $o -RedirectStandardError "$o.err"
  $null=$c.Handle; if(-not $c.WaitForExit(70000)){ 'RESULT  still running after 70 s'; $c.Kill() }; Start-Sleep 2
  $log=@(Get-Content $heard -Encoding utf8 | Select-Object -Skip $skip); $gone=(@($log -match '^REMOVED ') -replace '^REMOVED ','') -join ', '
  if($words -match 'tabs'){ $n=@(Get-Content C:\n\app.log).Count; Start-Sleep 4; $live=@(Get-Content C:\n\app.log | Select-Object -Skip $n | Where-Object { $_ -match '^ALIVE ' }) -replace '^ALIVE ',''; $gone=(@('One','Two','Three','Four','Five') | Where-Object { $live -notcontains $_ }) -join ', '; $want='One, Two' }
  elseif($words -match 'new entry'){ $want='Milk' }else{ $want='Milk, Bread' }
  $ok=if($gone -ceq $want){ 'RIGHT' }elseif(-not $gone -or $want.StartsWith("$gone,")){ 'TOO FEW, nothing wrong pressed' }else{ 'WRONG ROW' }
  "RESULT ===== $v | $task | $ok | wanted $want, gone $gone$(if($log -match 'ADDED'){' (Eggs came in)'})$(if(-not $reached){' (window NOT in front)'}) | exit $($c.ExitCode)"
  $k="$v | $app | $words | $place"; if(-not $sum[$k]){ $sum[$k]=@() }; $sum[$k]+=$ok
  if($ok -ne 'RIGHT' -or $round -eq 1){ Get-Content $o,"$o.err" -ErrorAction SilentlyContinue | Where-Object { $_ -match 'ok=|error|say|done' -and $_ -notmatch 'hosted services|consent|not verified|sharing only' } | ForEach-Object { "RESULT  client| $_" }
    Get-Content "C:\n\brain-$v.log" | Select-Object -Skip $before | ForEach-Object { "RESULT  brain | $(if($_.Length -gt 900){ $_.Substring(0,900) }else{ $_ })" } }
  Stop-Process -Name rowlist,otherapp,msedge -Force -ErrorAction SilentlyContinue; Start-Sleep 2 }
Case main msedge 'Remove the first two in one go' front 0; $sum=[ordered]@{}  # a first start is slow, repeated below
$order=@($versions.Keys | Where-Object { $brains[$_] })
foreach($round in 1..1){ foreach($v in $order){ foreach($place in 'front','behind'){
  foreach($app in 'rowlist','msedge'){
    foreach($t in 'Remove the first two in one go','Remove the first two one at a time','Remove Milk, new entry while thinking','Remove Milk, new entry while asked'){ Case $v $app $t $place $round; if($app -eq 'msedge'){ Case $v $app "$t (flat page)" $place $round } } }
  Case $v msedge 'Close the first two tabs in one go' $place $round } } }
"RESULT os $([Environment]::OSVersion.Version)"
$sum.Keys | ForEach-Object { "RESULT SUM $_ | $($sum[$_] -join '; ')" }
foreach($v in $order){ Get-Content "C:\n\brain-$v.err" | Select-Object -Last 8 | ForEach-Object { "RESULT  err $v | $_" }; $brains[$v].Kill() }; $web.Kill()
exit 0
