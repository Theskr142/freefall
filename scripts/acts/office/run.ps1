# Text by number into the boxes of LibreOffice: the font size and the style of a title, and the box that names the cell. Made-up words, a scripted planner; nothing leaves the runner.
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Runner only' }
$ErrorActionPreference='Continue'; $env:PYTHONUTF8='1'
$d='C:\p'; $n='C:\n'; $src="$($PWD.Path)"; New-Item -ItemType Directory $n,"$n\doc","$n\lo\profile\user" -Force | Out-Null
$versions=[ordered]@{ main='67d375713405aab12cea4bc5eadab121d822af71'; fix='0143c71706ec373b998cc21a04d708a626729374' }
Add-Type -Path $d\w.cs; Add-Type -AssemblyName System.Windows.Forms
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:$n\otherapp.exe $d\box.cs
$py=(Get-Command python).Source; $port=8930; $brains=@{}; $ports=@{}; $first=@($versions.Keys)[0]
foreach($v in $versions.Keys){ $r="C:\s-$v"; git clone -q --config core.autocrlf=false $src $r; git -C $r checkout -q $versions[$v]; if($LASTEXITCODE){ "RESULT $v is not here"; exit 1 }
  if($v -eq $first){ python -m pip install --disable-pip-version-check -q -e $r 2>&1 | Select-Object -Last 2 }
  $env:CARGO_TARGET_DIR="C:\t-$v"; cargo build --locked --manifest-path "$r\clients\Cargo.toml" -p freefall-windows --bin freefall-windows 2>&1 | Select-Object -Last 2
  if(-not (Test-Path "C:\t-$v\debug\freefall-windows.exe")){ "RESULT no client $v"; exit 1 }; Copy-Item "C:\t-$v\debug\freefall-windows.exe" "$n\ff-$v.exe"; "RESULT built $v $(git -C $r rev-parse --short HEAD) $((Get-FileHash "$n\ff-$v.exe").Hash.Substring(0,8))" }
$so='C:\Program Files\LibreOffice\program\soffice.exe'
foreach($try in 1..3){ if(Test-Path $so){ break }; $p=Start-Process choco -ArgumentList 'install','libreoffice-fresh','-y','--no-progress','--force' -PassThru -WindowStyle Hidden -RedirectStandardOutput "$n\choco$try.txt"; $null=$p.Handle
  if(-not $p.WaitForExit(600000)){ taskkill /T /F /PID $p.Id 2>&1 | Out-Null } }
if(-not (Test-Path $so)){ 'RESULT nothing measured: LibreOffice did not install'; Get-Content "$n\choco*.txt" -Tail 12; exit 1 }
"RESULT os $([Environment]::OSVersion.Version) libreoffice $((Get-Item $so).VersionInfo.ProductVersion)"
'<?xml version="1.0" encoding="UTF-8"?><oor:items xmlns:oor="http://openoffice.org/2001/registry" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><item oor:path="/org.openoffice.Office.Common/Misc"><prop oor:name="ShowTipOfTheDay" oor:op="fuse"><value>false</value></prop></item><item oor:path="/org.openoffice.Office.Common/Misc"><prop oor:name="FirstRun" oor:op="fuse"><value>false</value></prop></item></oor:items>' | Set-Content -Encoding UTF8 "$n\lo\profile\user\registrymodifications.xcu"
$sheet='<?xml version="1.0" encoding="UTF-8"?><office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" office:version="1.3" office:mimetype="application/vnd.oasis.opendocument.spreadsheet"><office:automatic-styles><style:style style:name="c" style:family="table-column"><style:table-column-properties style:column-width="3cm"/></style:style><style:style style:name="r" style:family="table-row"><style:table-row-properties style:row-height="1cm" style:use-optimal-row-height="false"/></style:style></office:automatic-styles><office:body><office:spreadsheet><table:table table:name="Sheet1"><table:table-column table:style-name="c" table:number-columns-repeated="6"/><table:table-row table:style-name="r"><table:table-cell office:value-type="float" office:value="3"><text:p>3</text:p></table:table-cell></table:table-row><table:table-row table:style-name="r"><table:table-cell office:value-type="float" office:value="4"><text:p>4</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="8"><text:p>8</text:p></table:table-cell></table:table-row><table:table-row table:style-name="r"><table:table-cell office:value-type="float" office:value="5"><text:p>5</text:p></table:table-cell></table:table-row><table:table-row table:style-name="r" table:number-rows-repeated="6"><table:table-cell/></table:table-row></table:table></office:spreadsheet></office:body></office:document>'
$letter='<?xml version="1.0" encoding="UTF-8"?><office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.3" office:mimetype="application/vnd.oasis.opendocument.text"><office:body><office:text><text:p>Shopping list</text:p><text:p>Milk and bread for the weekend.</text:p></office:text></office:body></office:document>'
foreach($v in $versions.Keys){ $port++; $ports[$v]=$port; $env:PYTHONPATH="C:\s-$v\src"; New-Item -ItemType Directory "$n\data-$v" -Force | Out-Null
  $brains[$v]=Start-Process $py -ArgumentList "$d\brain.py","$n\data-$v","$n\brain-$v.log","$port" -PassThru -WindowStyle Hidden -RedirectStandardError "$n\brain-$v.err" -RedirectStandardOutput "$n\brain-$v.out"
  for($i=0;$i -lt 60 -and -not (Test-Path "$n\brain-$v.log");$i++){Start-Sleep 1}; Start-Sleep 2; Get-Content "$n\brain-$v.log" | ForEach-Object { "RESULT brain $v $_" }; if(-not (Select-String -Path "$n\brain-$v.log" -SimpleMatch "s-$v" -Quiet)){ "RESULT brain $v runs the wrong files"; exit 1 } }
Remove-Item Env:PYTHONPATH
$sum=[ordered]@{}; $script:no=0
function Wait-Win($title,$s=60){ for($i=0;$i -lt $s*10;$i++){ $h=[W]::Find('',$title); if($h -ne [IntPtr]::Zero){ return $h }; Start-Sleep -Milliseconds 100 }; [IntPtr]::Zero }
function Cover { $q=Start-Process $n\otherapp.exe "$n\other.log",'message' -PassThru; for($i=0;$i -lt 60 -and -not $q.MainWindowHandle;$i++){ Start-Sleep -Milliseconds 250; $q.Refresh() }; Start-Sleep 1; [W]::Front($q.MainWindowHandle) }
function Stop-Apps { Stop-Process -Name soffice.bin,soffice,otherapp -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 1500 }
function Try-It($v,$words,$want,$place,$round){
  $script:no++; $task="$words, $place, round $round"; $calc=$want -like 'A1*'; $name=$(if($calc){'sums'}else{'letter'})+$script:no; $was=$(if($calc){$sheet}else{$letter}); $doc="$n\doc\$name.$(if($calc){'fods'}else{'fodt'})"; [IO.File]::WriteAllText($doc,$was)
  Start-Process $so "-env:UserInstallation=file:///C:/n/lo/profile --norestore --nologo --nofirststartwizard $doc"; $h=Wait-Win $name; if($h -eq [IntPtr]::Zero){ "RESULT ===== $v | $task | no window"; Stop-Apps; return }
  Start-Sleep 6; $reached=[W]::Front($h); [Windows.Forms.SendKeys]::SendWait('^{HOME}'); Start-Sleep 1; if(-not $calc){ [Windows.Forms.SendKeys]::SendWait('+{END}'); Start-Sleep 1 }
  if($place -eq 'behind'){ $reached=Cover }
  $o="$n\o.txt"; Remove-Item $o,"$o.err" -ErrorAction SilentlyContinue; $before=@(Get-Content "$n\brain-$v.log").Count
  $c=Start-Process "$n\ff-$v.exe" -ArgumentList '--brain',"ws://127.0.0.1:$($ports[$v])/v1/session",'--mode','background','--private','soffice.bin','--yes','--seconds','45','--text',"`"$task`"" -PassThru -NoNewWindow -RedirectStandardOutput $o -RedirectStandardError "$o.err"
  $null=$c.Handle; if(-not $c.WaitForExit(70000)){ 'RESULT  still running after 70 s'; $c.Kill() }; Start-Sleep 2
  $saved=[W]::Front($h); [Windows.Forms.SendKeys]::SendWait('^s'); Start-Sleep 4
  $told=(python "$d\$(if($calc){'judge.py'}else{'judgew.py'})" $doc $want 2>&1) -join ' '; $changed=(Get-Content $doc -Raw) -cne $was
  "RESULT ===== $v | $task | $told | exit $($c.ExitCode)$(if(-not $changed){' (NOT SAVED)'})$(if(-not ($reached -and $saved)){' (window NOT reached)'})"
  $k="$v | $words | $place"; if(-not $sum[$k]){ $sum[$k]=@(0,0) }; $sum[$k][1]++; if($told -like 'RIGHT*'){ $sum[$k][0]++ }
  Get-Content $o,"$o.err" -ErrorAction SilentlyContinue | Where-Object { $_ -match 'ok=|error|say|done' -and $_ -notmatch 'hosted services|consent|not verified|sharing only' } | ForEach-Object { "RESULT  client| $_" }
  Get-Content "$n\brain-$v.log" | Select-Object -Skip $before | ForEach-Object { "RESULT  brain | $_" }
  Stop-Apps }
$cases=[ordered]@{ 'Make the title bigger'='24'; 'Make the title a heading'='heading'; 'Go to B2 and write 12'='A1=3;A2=4;B2=12;A3=5' }
Try-It $first 'Make the title bigger' '24' front 0; $sum=[ordered]@{}  # a first start is slow, repeated below
foreach($round in 1..3){ foreach($v in $versions.Keys){ foreach($place in 'front','behind'){ foreach($t in $cases.Keys){ Try-It $v $t $cases[$t] $place $round } } } }
$sum.Keys | ForEach-Object { "RESULT SUM $_ | right $($sum[$_][0]) of $($sum[$_][1])" }
foreach($v in $versions.Keys){ Get-Content "$n\brain-$v.err" | Select-Object -Last 8 | ForEach-Object { "RESULT  err $v | $_" }; $brains[$v].Kill() }; exit 0
