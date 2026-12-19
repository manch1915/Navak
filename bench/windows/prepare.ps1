param(
  [Parameter(Mandatory)][ValidateSet('monitor','opencodexui')][string]$Product,
  [Parameter(Mandatory)][string]$OutDir,
  [string]$SevenZip='C:\Program Files\7-Zip\7z.exe',
  [string]$AssetDirectory
)
$ErrorActionPreference='Stop'
$spec=@{
  monitor=@{repo='Dimillian/CodexMonitor';tag='v0.7.67';name='Codex.Monitor_0.7.67_x64_en-US.msi';sha='5478ae574ec1b239c0127e4ce93460b99d0b5f43434d95c877ad7be6eba3e4fa'}
  opencodexui=@{repo='akerfourn/OpenCodexUI';tag='v1.16.0';name='OpenCodexUI-Portable-1.16.0.exe';sha='e9a1cbe64aaa85d57e7750652589d623b1f909764103f76666f0d96b1bc3e635'}
}[$Product]
if (Test-Path $OutDir) {throw 'Prepare into a new directory.'}
$dir=[IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutDir)).FullName
$payload=[IO.Directory]::CreateDirectory((Join-Path $dir 'payload')).FullName
$release=Join-Path $dir 'release.json'
$asset=Join-Path $dir $spec.name
$source='https://api.github.com/repos/'+$spec.repo+'/releases/tags/'+$spec.tag
if ($env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_ENVIRONMENT -eq 'github-hosted' -and $env:GH_TOKEN) {
  & gh api "repos/$($spec.repo)/releases/tags/$($spec.tag)" > $release
} else {
  & curl.exe -fsSL --retry 2 -o $release $source
}
if ($LASTEXITCODE) {throw 'Release metadata unavailable.'}
$info=(Get-Content -Raw $release|ConvertFrom-Json).assets|Where-Object name -eq $spec.name
if($info.digest -ne ('sha256:'+$spec.sha)) {throw 'Pinned hash differs from release API.'}
if ($AssetDirectory) {$asset=(Get-Item (Join-Path $AssetDirectory $spec.name)).FullName}
else {
  & curl.exe -fsSL --retry 2 -o $asset $info.browser_download_url
  if($LASTEXITCODE){throw 'Asset download failed.'}
}
if((Get-FileHash $asset).Hash -ne $spec.sha -or (Get-Item $asset).Length -ne $info.size) {throw 'Asset integrity failed.'}
if($Product -eq 'monitor') {
  & $SevenZip x -y -bd -bso0 "-o$payload" $asset | Out-Null
  if($LASTEXITCODE){throw 'MSI payload extraction failed.'}
  # 7-Zip extracts MSI File primary keys. Restore long names from the File table.
  $installer=New-Object -ComObject WindowsInstaller.Installer
  $db=$installer.OpenDatabase($asset,0)
  $view=$db.OpenView('SELECT * FROM File'); [void]$view.Execute()
  while ($row=$view.Fetch()) {
    $entry=Get-Item -LiteralPath (Join-Path $payload $row.StringData(1))
    if($entry.Length -ne $row.IntegerData(4)){throw 'MSI File table size mismatch.'}
    $longName=$row.StringData(3).Split('|')[-1]
    if ([IO.Path]::GetFileName($longName) -ne $longName){throw 'Invalid MSI target file name.'}
    Rename-Item -LiteralPath $entry.FullName -NewName $longName
  }
  $exe='codex-monitor.exe'
} else {
  & $SevenZip e -y -bd -bso0 "-o$dir" $asset 'app-64.7z' -r | Out-Null
  if($LASTEXITCODE){throw 'Portable container extraction failed.'}
  & $SevenZip x -y -bd -bso0 "-o$payload" (Join-Path $dir 'app-64.7z') | Out-Null
  if($LASTEXITCODE){throw 'Portable payload extraction failed.'}
  $exe='OpenCodexUI.exe'
}
$files=@(Get-ChildItem -LiteralPath $payload -Recurse -File | Sort-Object FullName | ForEach-Object {
  [pscustomobject]@{name=$_.FullName.Substring($payload.Length+1);bytes=$_.Length}
})
$receipt=[ordered]@{repo=$spec.repo;tag=$spec.tag;file=$spec.name;sha256=$spec.sha;assetUrl=$info.browser_download_url;downloadBytes=$info.size;payloadBytes=[int64]($files|Measure-Object bytes -Sum).Sum;payloadFiles=$files;executable=$exe}
$receipt|ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $dir 'package.json')
if(!(Test-Path -LiteralPath (Join-Path $payload $exe))){throw 'Main executable missing.'}
Write-Output (Join-Path $payload $exe)
