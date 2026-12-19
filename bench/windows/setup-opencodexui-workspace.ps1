param([string]$Executable,[string]$ArgsText,[string]$Working,[string[]]$Block,[string]$Output,[string]$SettingsFile)
$ErrorActionPreference='Stop'
if($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows' -or [IO.Path]::GetFileName($Executable) -cne 'OpenCodexUI.exe') {
  throw 'The normal Start action may run only on the disposable hosted Windows client.'
}
$receipt=[ordered]@{state='unavailable';invoked=$false;persisted=$false;treeClosed=$false}
$bench=$null
try {
  if(Test-Path $SettingsFile){throw 'Expected a fresh OpenCodexUI profile.'}
  $portFile=Join-Path (Split-Path -Parent $SettingsFile) 'DevToolsActivePort'
  if(Test-Path $portFile){throw 'Expected a fresh preparation endpoint.'}
  $bench=[DesktopBench]::new()
  $bench.Launch($Executable,($ArgsText+' --remote-debugging-port=0 --remote-debugging-address=127.0.0.1 --force-renderer-accessibility'),$Working,$Block)
  $bench.Observe('OpenCodexUI',60000)
  $clock=[Diagnostics.Stopwatch]::StartNew()
  while(!(Test-Path $portFile) -and $clock.ElapsedMilliseconds -lt 10000){[Threading.Thread]::Sleep(100)}
  $port=[int]@(Get-Content -LiteralPath $portFile)[0]
  if($port -lt 1 -or $port -gt 65535){throw 'Invalid preparation port.'}
  $listeners=@(Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction Stop)
  $ids=@($bench.Pids())
  if(!$listeners.Count -or @($listeners|Where-Object {$_.OwningProcess -notin $ids -or $_.LocalAddress -notin '127.0.0.1','::1'}).Count){throw 'Preparation endpoint must be loopback-only and owned by this job.'}
  $renderer=Join-Path (Split-Path -Parent $Executable) 'resources/app.asar/dist/renderer/index.html'
  & node (Join-Path $PSScriptRoot 'start-opencodexui.mjs') $portFile $renderer
  if($LASTEXITCODE){throw 'The local Chromium accessibility action did not complete.'}
  $receipt.action='local-renderer-accessibility-start'
  $receipt.invoked=$true
  # The real handler asynchronously persists onboardingCompleted through settings.update.
  $timer=[Diagnostics.Stopwatch]::StartNew()
  while($timer.ElapsedMilliseconds -lt 10000) {
    try {$saved=Get-Content -LiteralPath $SettingsFile -Raw -ErrorAction Stop|ConvertFrom-Json; $receipt.persisted=$saved.onboardingCompleted -eq $true}
    catch {$receipt.persisted=$false}
    if($receipt.persisted){break}
    [Threading.Thread]::Sleep(100)
  }
  if(!$receipt.persisted){throw 'The ordinary Start action did not persist in the isolated profile.'}
  $receipt.mainExitedOnClose=$bench.CloseMain()
  $receipt.state='start-completed'
} catch {$receipt.error=$_.Exception.Message;throw}
finally {
  try {if($bench){$bench.Dispose();$bench.CheckFocus();$receipt.treeClosed=$true}}
  finally {$receipt|ConvertTo-Json|Set-Content -Encoding utf8 (Join-Path $Output 'workspace-setup.json')}
}
