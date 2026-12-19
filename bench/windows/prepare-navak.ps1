param([Parameter(Mandatory)][ValidatePattern('^v[0-9]+\.[0-9]+\.[0-9]+$')][string]$Tag,
  [Parameter(Mandatory)][string]$OutDir,[string]$SevenZip='C:\Program Files\7-Zip\7z.exe')
$ErrorActionPreference='Stop'
if(Test-Path $OutDir){throw 'Prepare into a new directory.'}
$dir=[IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutDir)).FullName
$meta=Join-Path $dir 'release.json'
& curl.exe -fsSL --retry 2 -o $meta ("https://api.github.com/repos/manch1915/Navak/releases/tags/"+$Tag)
if($LASTEXITCODE){throw 'Release is not available anonymously.'}
$r=Get-Content -Raw $meta | ConvertFrom-Json
if($r.draft -or $r.prerelease -or $r.tag_name -cne $Tag){throw 'Expected the tagged public production release.'}
$package=@($r.assets|Where-Object name -match '(?i)-full\.nupkg$')
if($package.Count -ne 1){throw 'Expected one full Windows release package.'}
$setupName='Navak.Desktop-win-Setup.exe'
foreach($name in 'SHA256SUMS',$setupName,$package[0].name) {
  $assets=@($r.assets|Where-Object name -ceq $name)
  if($assets.Count -ne 1 -or [IO.Path]::GetFileName($name) -cne $name){throw 'Invalid asset.'}
  $a=$assets[0]; $out=Join-Path $dir $name
  & curl.exe -fsSL --retry 2 -o $out $a.browser_download_url
  if($LASTEXITCODE){throw 'Asset download failed.'}
  $sha=(Get-FileHash $out).Hash.ToLowerInvariant()
  if($a.digest -cne ('sha256:'+$sha) -or (Get-Item $out).Length -ne $a.size){throw 'Asset digest/length differs.'}
  if($name -eq 'SHA256SUMS') {$sums=Get-Content -LiteralPath $out}
  elseif(@($sums|Where-Object {$_ -ceq "$sha  $name"}).Count -ne 1){throw 'Release checksum list differs.'}
}
$unpacked=Join-Path $dir 'unpacked'
& $SevenZip x -y -bd -bso0 "-o$unpacked" (Join-Path $dir $package[0].name) | Out-Null
if($LASTEXITCODE){throw 'Full-package extraction failed.'}
$ui=@(Get-ChildItem -Recurse -File -LiteralPath $unpacked -Filter 'navak-app.exe')
if($ui.Count -ne 1 -or !(Test-Path (Join-Path $ui[0].DirectoryName 'navak-engine.exe'))){throw 'Full client payload missing.'}
$payload=$ui[0].DirectoryName
$files=@(Get-ChildItem -LiteralPath $payload -Recurse -File | Sort-Object FullName | ForEach-Object {
  [pscustomobject]@{name=$_.FullName.Substring($payload.Length+1);bytes=$_.Length}
})
$setup=Get-Item (Join-Path $dir $setupName)
@{tag=$Tag;setup=$setup.Name;downloadBytes=$setup.Length;setupSha256=(Get-FileHash $setup.FullName).Hash;package=$package[0].name;packageSha256=$package[0].digest;payloadBytes=[int64]($files|Measure-Object bytes -Sum).Sum;payloadFiles=$files}|ConvertTo-Json -Depth 5|Set-Content -Encoding utf8 (Join-Path $dir 'package.json')
Write-Output $ui[0].FullName
