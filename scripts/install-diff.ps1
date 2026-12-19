# What an installation leaves behind: a snapshot of the places an installer
# writes to in the user's registry and profile, and a comparison of two.
#
#   pwsh -File scripts/install-diff.ps1 -Snapshot before.json
#   pwsh -File scripts/install-diff.ps1 -Before before.json -After after.json
#
# Snapshot: HKCU Uninstall, Run, Environment and AppUserModelId keys with their
# values (recursively), the key names right under HKCU\Software and
# HKCU\Software\Classes, HKLM's Uninstall and Software key names, and the
# entries of %LOCALAPPDATA%, %LOCALAPPDATA%\Programs, %APPDATA%, %TEMP% (one
# level), the Start menu and the desktop (all levels).
#
# Compare prints every added and removed item. Items whose text matches
# -Pattern (default: navak or velopack) are traces of the installation and fail
# the comparison (exit 1); the rest is shown as background noise of the machine.
# An added item that also matches -Known is a leftover already written down
# (the packager's own log folder): it is printed as KNOWN and does not fail.

[CmdletBinding(DefaultParameterSetName = 'Snapshot')]
param(
    [Parameter(ParameterSetName = 'Snapshot', Mandatory)] [string]$Snapshot,
    [Parameter(ParameterSetName = 'Compare', Mandatory)] [string]$Before,
    [Parameter(ParameterSetName = 'Compare', Mandatory)] [string]$After,
    [Parameter(ParameterSetName = 'Compare')] [string]$Pattern = 'navak|velopack',
    # Added items the uninstaller is known to leave: listed, never a failure.
    [Parameter(ParameterSetName = 'Compare')] [string]$Known = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-RegistryItems([string]$path, [switch]$Recurse, [switch]$NamesOnly) {
    if (-not (Test-Path -LiteralPath $path)) { return }
    $keys = @(Get-Item -LiteralPath $path)
    $children = if ($Recurse) {
        Get-ChildItem -LiteralPath $path -Recurse -ErrorAction SilentlyContinue
    } else {
        Get-ChildItem -LiteralPath $path -ErrorAction SilentlyContinue
    }
    if ($NamesOnly) {
        foreach ($k in $children) { "reg:$($k.Name)" }
        return
    }
    foreach ($k in $keys + @($children)) {
        "reg:$($k.Name)"
        foreach ($name in $k.GetValueNames()) {
            # As stored: %VAR% in REG_EXPAND_SZ stays unexpanded.
            $data = $k.GetValue($name, $null, 'DoNotExpandEnvironmentNames')
            if ($data -is [array]) { $data = $data -join ',' }
            "val:$($k.Name)|$name=$data"
        }
    }
}

function Get-FileItems([string]$path, [switch]$Recurse) {
    if (-not $path -or -not (Test-Path -LiteralPath $path)) { return }
    $items = if ($Recurse) {
        Get-ChildItem -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
    } else {
        Get-ChildItem -LiteralPath $path -Force -ErrorAction SilentlyContinue
    }
    foreach ($i in $items) { "file:$($i.FullName)" }
}

function New-Snapshot {
    $desktop = [Environment]::GetFolderPath('Desktop')
    $startMenu = [Environment]::GetFolderPath('StartMenu')
    $items = [System.Collections.Generic.List[string]]::new()
    $add = { param($list) foreach ($x in @($list)) { if ($x) { $items.Add($x) } } }
    & $add (Get-RegistryItems 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -Recurse)
    & $add (Get-RegistryItems 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Recurse)
    & $add (Get-RegistryItems 'HKCU:\Environment' -Recurse)
    & $add (Get-RegistryItems 'HKCU:\Software\Classes\AppUserModelId' -Recurse)
    & $add (Get-RegistryItems 'HKCU:\Software' -NamesOnly)
    & $add (Get-RegistryItems 'HKCU:\Software\Classes' -NamesOnly)
    & $add (Get-RegistryItems 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -NamesOnly)
    & $add (Get-RegistryItems 'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall' -NamesOnly)
    & $add (Get-RegistryItems 'HKLM:\Software' -NamesOnly)
    & $add (Get-FileItems $env:LOCALAPPDATA)
    & $add (Get-FileItems (Join-Path $env:LOCALAPPDATA 'Programs'))
    & $add (Get-FileItems $env:APPDATA)
    & $add (Get-FileItems $env:TEMP)
    & $add (Get-FileItems $startMenu -Recurse)
    & $add (Get-FileItems $desktop -Recurse)
    $items | Sort-Object -Unique
}

if ($PSCmdlet.ParameterSetName -eq 'Snapshot') {
    $list = @(New-Snapshot)
    ConvertTo-Json -InputObject $list -Depth 2 | Set-Content -LiteralPath $Snapshot -Encoding utf8
    Write-Host "install-diff: $($list.Count) items -> $Snapshot"
    exit 0
}

function Read-Snapshot([string]$Path) {
    $text = Get-Content -LiteralPath $Path -Raw -Encoding UTF8
    if ($text -notmatch '^\s*[\["]') { throw "Expected a snapshot array or a legacy single entry in $Path" }
    # Windows PowerShell returns a JSON array as one pipeline object. Enumerate its entries explicitly.
    $rows = if ($PSVersionTable.PSVersion.Major -ge 7) {
        # Keep [null] and nested arrays distinct from [] and a string, respectively.
        ,(ConvertFrom-Json -InputObject $text -NoEnumerate)
    } else {
        ,(ConvertFrom-Json -InputObject $text)
    }
    $items = [System.Collections.Generic.HashSet[string]]::new()
    foreach ($row in $rows) {
        if ($row -isnot [string]) { throw "Invalid snapshot entry in $Path" }
        [void]$items.Add($row)
    }
    return ,$items
}

$old = Read-Snapshot $Before
$new = Read-Snapshot $After
$added = @($new | Where-Object { -not $old.Contains($_) } | Sort-Object)
$removed = @($old | Where-Object { -not $new.Contains($_) } | Sort-Object)
$traces = @()
Write-Host "install-diff: $($old.Count) items before, $($new.Count) after; $($added.Count) added, $($removed.Count) removed"
foreach ($x in $added) {
    $hit = $x -match $Pattern
    $expected = $hit -and $Known -and ($x -match $Known)
    if ($hit -and -not $expected) { $traces += "added   $x" }
    Write-Host ('{0} + {1}' -f ($(if ($expected) { 'KNOWN' } elseif ($hit) { 'TRACE' } else { 'noise' })), $x)
}
foreach ($x in $removed) {
    $hit = $x -match $Pattern
    if ($hit) { $traces += "removed $x" }
    Write-Host ('{0} - {1}' -f ($(if ($hit) { 'TRACE' } else { 'noise' })), $x)
}
if ($traces) {
    Write-Host "install-diff: FAIL, $($traces.Count) items matching '$Pattern' differ:" -ForegroundColor Red
    $traces | ForEach-Object { Write-Host "  $_" }
    exit 1
}
Write-Host "install-diff: PASS, nothing matching '$Pattern' differs" -ForegroundColor Green
exit 0
