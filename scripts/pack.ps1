# Packs a distribution folder (`just dist`) into a Velopack release: Setup.exe,
# the full package, a delta against the previous release in the same output
# folder, and the release feed. Needs `vpk` on PATH (a .NET tool; installed in
# CI only, see .github/workflows/installer.yml).
#
# Usage: pwsh -File scripts/pack.ps1 -DistDir dist/navak-0.1.0 -Version 0.1.0 [-OutputDir releases]
#
# The package id decides the install folder, %LOCALAPPDATA%\<PackId>, and
# Velopack deletes that whole folder on uninstall. Navak keeps sessions and
# settings in %LOCALAPPDATA%\Navak and %APPDATA%\Navak, so the id must never be
# "Navak": an uninstall would take the user's data with it.

[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$DistDir,
    [Parameter(Mandatory)] [string]$Version,
    [string]$OutputDir = 'releases',
    [string]$PackId = 'Navak.Desktop',
    # Start menu only: a console-heavy tool does not need a desktop icon.
    [string]$Shortcuts = 'StartMenuRoot'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot

if ($PackId -ieq 'Navak') {
    throw "pack: package id 'Navak' would install into %LOCALAPPDATA%\Navak, the user's data folder, and uninstall would delete it"
}
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "pack: -Version must be X.Y.Z, got '$Version'" }
$DistDir = (Resolve-Path -LiteralPath $DistDir).Path
$verified = & (Join-Path $PSScriptRoot 'check-dist-files.ps1') -Directory $DistDir
Write-Host "pack: verified $verified files against SHA256SUMS"
$built = (Get-Item -LiteralPath (Join-Path $DistDir 'navak.exe')).VersionInfo.ProductVersion
if ($built -ne $Version) { Write-Host "pack: warning: navak.exe says $built, packing as $Version" -ForegroundColor Yellow }
New-Item -ItemType Directory -Force $OutputDir | Out-Null
$OutputDir = (Resolve-Path -LiteralPath $OutputDir).Path
$icon = Join-Path $root 'assets/windows/navak.ico'

$vpkArgs = @(
    # Root options go before the command; plain console output for CI logs.
    '--verbose', '--legacyConsole', '--yes',
    'pack',
    '--packId', $PackId,
    '--packVersion', $Version,
    # The executables are x64; without it vpk marks the package x86.
    '--runtime', 'win-x64',
    '--packDir', $DistDir,
    '--mainExe', 'navak-app.exe',
    '--packTitle', 'Navak',
    '--packAuthors', 'Navak',
    '--icon', $icon,
    '--splashImage', (Join-Path $root 'assets/windows/installer.jpg'),
    '--splashProgressColor', '#F5B584',
    '--shortcuts', $Shortcuts,
    '--outputDir', $OutputDir
)
Write-Host "pack: vpk $($vpkArgs -join ' ')"
& vpk @vpkArgs
if ($LASTEXITCODE -ne 0) { throw "pack: vpk exited with $LASTEXITCODE" }

Write-Host "pack: $OutputDir"
Get-ChildItem -LiteralPath $OutputDir -File | Sort-Object Name | ForEach-Object {
    '{0,-50} {1,12:N0} bytes {2,8:N2} MB' -f $_.Name, $_.Length, ($_.Length / 1MB)
} | Write-Host
