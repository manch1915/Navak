param([string]$Executable,[string]$ArgsText,[string]$Working,[string[]]$Block,[string]$Output,[string]$SettingsFile)
$ErrorActionPreference='Stop'
if($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows' -or [IO.Path]::GetFileName($Executable) -cne 'OpenCodexUI.exe') {
  throw 'The normal Start action may run only on the disposable hosted Windows client.'
}
$receipt=[ordered]@{state='unavailable';invoked=$false;persisted=$false;treeClosed=$false}
$bench=$null
try {
  $fx=Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319'
  $helper=Join-Path $Output 'start-control.exe'
  $refs=@('UIAutomationClient.dll','UIAutomationTypes.dll','WindowsBase.dll')|ForEach-Object {'/reference:'+[IO.Path]::GetFullPath("$fx/WPF/$_")}
  & "$fx/csc.exe" /nologo /optimize+ /target:winexe "/out:$helper" @refs (Join-Path $PSScriptRoot 'StartOnPrivateDesktop.cs')
  if($LASTEXITCODE){throw 'The UI Automation control did not compile.'}
  if(Test-Path $SettingsFile){throw 'Expected a fresh OpenCodexUI profile.'}
  $bench=[DesktopBench]::new()
  $bench.Launch($Executable,$ArgsText,$Working,$Block)
  $bench.Observe('OpenCodexUI',60000)
  $info=[Diagnostics.ProcessStartInfo]::new($helper)
  $info.UseShellExecute=$false; $info.CreateNoWindow=$true
  $message=Join-Path $Output 'start-control.txt'
  foreach($arg in @($bench.Window.ToInt64(),$bench.MainPid,'app',$message,$bench.PrivateDesktopName)){$info.ArgumentList.Add([string]$arg)}
  $p=[Diagnostics.Process]::Start($info)
  try {
    if(!$p.WaitForExit(25000)){$p.Kill();$p.WaitForExit();throw 'No timely response from the isolated welcome control.'}
    if($p.ExitCode -ne 0){throw "Start was unavailable in the validated window: $(Get-Content -Raw $message)"}
  } finally {$p.Dispose()}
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
