param([string]$Output=(Join-Path $PSScriptRoot ('selftest-'+[Guid]::NewGuid().ToString('N'))))
$ErrorActionPreference='Stop'
$bin=[IO.Directory]::CreateDirectory((Join-Path $Output 'bin')).FullName
$file=Join-Path $bin 'Fixture.exe'
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$file" /reference:System.Windows.Forms.dll /reference:System.Drawing.dll (Join-Path $PSScriptRoot 'Fixture.cs')
if($LASTEXITCODE){throw 'Fixture compilation failed.'}
$data=Join-Path $Output 'data'
& (Join-Path $PSScriptRoot 'measure.ps1') -Product fixture -Executable $file -Output $data -Trials 2
$allRows=@()
foreach($i in 1,2) {
  $r=Get-Content -Raw (Join-Path $data "trial-$i.json") | ConvertFrom-Json
  if ($r.status -ne 'captured' -or !$r.cleanClose -or $r.visibleMs -gt $r.responsiveMs) {throw 'Window recognition or close failed.'}
  foreach($s in $r.samples) {
    $sum=($s.processes|Measure-Object privateWorkingSet -Sum).Sum
    if ($sum -ne $s.privateWorkingSet -or $sum -lt 16MB -or $s.privateCommit -lt 16MB) {throw 'Invalid memory sum.'}
    $allRows+=$s.processes
  }
  $frame=Get-Item (Join-Path $data "frame-$i.png")
  if ($frame.Length -lt 800) {throw 'Capture too small.'}
}
$survivors=@($allRows|Sort-Object pid -Unique|ForEach-Object {Get-Process -Id $_.pid -ErrorAction SilentlyContinue} | Where-Object ProcessName -eq Fixture)
if($survivors.Count){throw 'Fixture remained alive after disposing job.'}
$marker=Join-Path $Output 'marker.json'
@{product='fixture';control='accounting fixture label';frame='data/frame-1.png';x=7;y=28;width=220;height=30} | ConvertTo-Json | Set-Content -Encoding utf8 $marker
$readiness=Join-Path $Output 'readiness'
& (Join-Path $PSScriptRoot 'measure.ps1') -Product fixture -Executable $file -Output $readiness -Trials 1 -ReadyMarker $marker
$observed=Get-Content -Raw (Join-Path $readiness 'trial-1.json')|ConvertFrom-Json
if ($observed.controlVisibleMs -lt $observed.responsiveMs -or $observed.status -ne 'captured'){throw 'Visual marker not observed.'}
Write-Output 'PASS: two idle launches and one visual readiness trial, visible and responsive window, per-PID memory snapshots, 16 MiB child, screenshots and cleanup.'
