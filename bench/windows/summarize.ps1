param([Parameter(Mandatory)][string]$Root,[string]$StatesCsv)
$ErrorActionPreference='Stop'
function Median($numbers) {
  $v=@($numbers | Sort-Object)
  if (!$v.Count) {return $null}
  $m=[int][Math]::Floor($v.Count/2)
  if ($v.Count%2) {return $v[$m]}
  return ([double]$v[$m-1]+[double]$v[$m])/2
}
$rootPath=(Resolve-Path -LiteralPath $Root).Path
$states=@{}
if($StatesCsv) {
  foreach($item in Import-Csv -LiteralPath $StatesCsv) {
    if(!$item.series -or !$item.trial -or !$item.state){throw 'states CSV requires series,trial,state.'}
    $key=$item.series+'#'+$item.trial
    if($states.ContainsKey($key)){throw 'Duplicate trial state.'}
    $states[$key]=$item.state
  }
}
$rows=@(foreach($file in Get-ChildItem -LiteralPath $rootPath -Recurse -File -Filter 'trial-*.json') {
  $r=Get-Content -Raw $file.FullName|ConvertFrom-Json
  $machine=Get-Content -Raw (Join-Path $file.DirectoryName 'environment.json')|ConvertFrom-Json
  $series=$file.DirectoryName.Substring($rootPath.Length).TrimStart('\','/').Replace('\','/')
  if(!$series){$series='.'}
  $blockFile=Join-Path $file.Directory.Parent.FullName 'block.json'
  $blockKey=if(Test-Path $blockFile) {$block=Get-Content -Raw $blockFile|ConvertFrom-Json;($block.runId,$block.attempt,$block.replica)-join ':'}else{$null}
  $state=$states[$series+'#'+$r.trial]
  if(!$state){$state='unreviewed'}
  $ws=$null; $commit=$null; $priv=$null
  if($r.samples.Count) {
    $ws=Median $r.samples.workingSet
    $commit=Median $r.samples.privateCommit
    $priv=Median $r.samples.privateWorkingSet
  }
  $closedSamples = @($r.afterClose | Where-Object { $null -ne $_.privateWorkingSet })
  $afterClose = $null
  if ($closedSamples.Count -eq 3) {
    $afterClose = [ordered]@{
      mainProcessExited = $r.cleanClose
      privateWorkingSet = Median $closedSamples.privateWorkingSet
      privateCommit = Median $closedSamples.privateCommit
      workingSet = Median $closedSamples.workingSet
      remainingProcesses = @($closedSamples[-1].processes | ForEach-Object name)
    }
  }
  [pscustomobject]@{
    series = $series; block = $blockKey; trial = $r.trial; product = $r.product
    phase = $r.phase; mode = $r.mode; status = $r.status; state = $state
    os = $machine.build; image = $machine.runnerImage; cpu = $machine.cpu; ram = $machine.ramBytes
    gpu = ($machine.gpu | ConvertTo-Json -Depth 3 -Compress); locale = $machine.locale
    dpi = $machine.systemDpi; width = $machine.monitorWidth; height = $machine.monitorHeight
    sha256 = $machine.sha256; commonCodexSha256 = $machine.commonCodexSha256
    visibleMs = $r.visibleMs; responsiveMs = $r.responsiveMs; controlVisibleMs = $r.controlVisibleMs
    privateWorkingSet = $priv; privateCommit = $commit; workingSet = $ws; afterClose = $afterClose
  }
})
if(!$rows.Count){throw 'No trial receipts under the supplied root.'}
$eligible=@($rows | Where-Object {$_.status -eq 'captured' -and $_.state -eq 'workspace' -and $_.mode -eq 'idle'})
$paired=@(foreach($b in $eligible | Where-Object block | Group-Object -Property block,phase,os,image,cpu,ram,gpu,locale,dpi,width,height) {
  if ($b.Count -eq 3 -and (($b.Group.product|Sort-Object)-join ',') -eq 'monitor,navak,opencodexui') {$b.Group}
})
$groups=@(foreach($g in $paired | Group-Object -Property product,phase,sha256,os,image,cpu,ram,gpu,locale,dpi,width,height) {
  $stats=[ordered]@{}
  foreach($metric in 'visibleMs','responsiveMs','privateWorkingSet','privateCommit','workingSet') {
    $values=@($g.Group | ForEach-Object {$_.$metric})
    $range=$values|Measure-Object -Minimum -Maximum
    $stats[$metric]=@{median=Median $values;min=$range.Minimum;max=$range.Maximum}
  }
  [pscustomobject]@{cohort=$g.Name;n=$g.Count;series=@($g.Group.series);metrics=$stats}
})
@{allTrials=$rows;fullyPairedWorkspaceIdleGroups=$groups} | ConvertTo-Json -Depth 7
