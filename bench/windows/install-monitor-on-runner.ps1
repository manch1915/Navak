$ErrorActionPreference='Stop'
if($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows'){throw 'A disposable hosted Windows runner is required.'}
$dir=Join-Path $env:RUNNER_TEMP 'client-monitor'
$pkg=Get-Content -LiteralPath (Join-Path $dir 'package.json') -Raw|ConvertFrom-Json
$file=Join-Path $dir 'Codex.Monitor_0.7.67_x64_en-US.msi'
$target=Join-Path $env:ProgramW6432 'Codex Monitor'
$receipt=[ordered]@{installed=$false;version='0.7.67'}
try {
  if((Get-FileHash -LiteralPath $file).Hash -ne '5478ae574ec1b239c0127e4ce93460b99d0b5f43434d95c877ad7be6eba3e4fa' -or $pkg.tag -ne 'v0.7.67'){throw 'Unexpected Monitor package.'}
  if(Test-Path -LiteralPath $target){throw 'The runner already has a Monitor installation.'}
  $runtime=Get-Content -Raw -LiteralPath (Join-Path $env:RUNNER_TEMP 'webview2-runtime.json')|ConvertFrom-Json
  if(!$runtime.available){throw 'Verified WebView2 must be present before normal MSI installation.'}
  $p=Start-Process -FilePath "$env:SystemRoot\System32\msiexec.exe" -ArgumentList ('/i "'+$file+'" /qn /norestart') -WindowStyle Hidden -Wait -PassThru
  $receipt.installerExit=$p.ExitCode
  if($p.ExitCode -notin 0,3010){throw 'Silent MSI installation failed.'}
  $files=@(Get-ChildItem -LiteralPath $target -Recurse -File)
  $payload=Join-Path $dir 'payload'
  foreach($item in @($pkg.payloadFiles)){
    $installed=Get-Item -LiteralPath (Join-Path $target $item.name)
    if((Get-FileHash -LiteralPath $installed.FullName).Hash -ne (Get-FileHash -LiteralPath (Join-Path $payload $item.name)).Hash){throw 'Installed and extracted payloads differ.'}
  }
  $receipt.installed=$true; $receipt.installedFileCount=$files.Count; $receipt.installedBytes=[int64]($files|Measure-Object Length -Sum).Sum
  $pathFile=Join-Path $env:RUNNER_TEMP 'client-paths.json'
  $paths=Get-Content -Raw -LiteralPath $pathFile|ConvertFrom-Json -AsHashtable
  $paths.monitor=(Get-Item -LiteralPath (Join-Path $target $pkg.executable)).FullName
  $paths|ConvertTo-Json|Set-Content -LiteralPath $pathFile
} catch {$receipt.error=$_.Exception.Message;throw}
finally {$receipt|ConvertTo-Json|Set-Content (Join-Path $env:RUNNER_TEMP 'monitor-msi.json')}
