param([Parameter(Mandatory)][string]$Receipt)
$ErrorActionPreference='Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or $env:GITHUB_ACTIONS -ne 'true'){throw 'Dependency preparation requires a disposable hosted Windows runner.'}
# The MSI's WVRTInstalledSystem/User searches use this EdgeUpdate product identifier.
$key='SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
function Get-Runtime {
  foreach($scope in 'LocalMachine','CurrentUser') {
    $root=if($scope -eq 'LocalMachine'){[Environment]::GetFolderPath('ProgramFilesX86')}else{[Environment]::GetFolderPath('LocalApplicationData')}
    foreach($view in 'Registry32','Registry64'){
      $hive=[Microsoft.Win32.RegistryKey]::OpenBaseKey($scope,$view)
      try {$client=$hive.OpenSubKey($key); if(!$client){continue};try{$pv=[string]$client.GetValue('pv')}finally{$client.Dispose()}}finally{$hive.Dispose()}
      if($pv -notmatch '^\d+\.\d+\.\d+\.\d+$' -or $pv -eq '0.0.0.0'){continue}
      $base=Join-Path $root "Microsoft/EdgeWebView/Application/$pv"
      $file=Join-Path $base 'msedgewebview2.exe'
      if(!(Test-Path -LiteralPath $file -PathType Leaf)){continue}
      $sig=Get-AuthenticodeSignature -LiteralPath $file
      if($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch '(?:^|, )O=Microsoft Corporation(?:,|$)'){throw 'Runtime signature is not valid for Microsoft Corporation.'}
      return @{version=$pv;scope=$scope;directory=$base;exeSha256=(Get-FileHash -LiteralPath $file).Hash.ToLowerInvariant()}
    }
  }
}
$record=[ordered]@{available=$false;installedForBenchmark=$false}
try {
  $runtime=Get-Runtime
  if(!$runtime) {
    # Microsoft winget-pkgs manifest 18769f3c6080e5f0c74b69169a2f938e9200be12, x64 standalone installer.
    $url='https://msedge.sf.dl.delivery.mp.microsoft.com/filestreamingservice/files/d12b912b-206f-4527-a4ae-0133f69b69e6/MicrosoftEdgeWebView2RuntimeInstallerX64.exe'
    $sha='6cc7c2c8b4b220aac1d593aa80b1bec425933cfc5c57f2a0156409fc13580e01'
    $installer=Join-Path $env:RUNNER_TEMP 'MicrosoftEdgeWebView2RuntimeInstallerX64.exe'
    & curl.exe -fsSL --retry 2 --connect-timeout 20 --max-time 240 -o $installer $url
    if($LASTEXITCODE -or (Get-FileHash -LiteralPath $installer).Hash -ne $sha){throw 'The Microsoft runtime installer failed its digest check.'}
    $sig=Get-AuthenticodeSignature -LiteralPath $installer
    if($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch '(?:^|, )O=Microsoft Corporation(?:,|$)'){throw 'Unexpected runtime installer signature.'}
    $p=Start-Process -FilePath $installer -ArgumentList '/silent','/install' -WindowStyle Hidden -Wait -PassThru
    $record.installerExit=$p.ExitCode; $record.installerSha256=$sha
    $runtime=Get-Runtime
    if(!$runtime){throw 'A registered usable WebView2 runtime is still unavailable.'}
    $record.installedForBenchmark=$true
  }
  $record.available=$true; $record.scope=$runtime.scope; $record.version=$runtime.version; $record.exeSha256=$runtime.exeSha256
  "NAVAK_BENCH_WEBVIEW2_RUNTIME=$($runtime.directory)" >> $env:GITHUB_ENV
} catch {$record.error=$_.Exception.Message;throw}
finally {$record|ConvertTo-Json|Set-Content -Encoding utf8 -LiteralPath $Receipt}
