# Fetches Microsoft's ConPTY (`conpty.dll` + `OpenConsole.exe`) from nuget.org
# at the pinned version, checks the SHA-256 of the package and of both files,
# and copies the two files into each folder given. The terminal loads them only
# from the folder of the running exe and only with these exact hashes
# (crates/navak-win/src/pty/loader.rs); the constants there and here must match.
#
# The package is cached in .local/conpty/<version>/ (git-ignored); a cached
# copy is checked again on every run. The binaries are never committed.
#
# Usage: powershell -File scripts/conpty.ps1 <folder> [<folder> ...]
# Exit code 0 only when every folder got both checked files.

[CmdletBinding()]
param(
    [Parameter(Mandatory, ValueFromRemainingArguments)] [string[]]$Destination
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot

$id = 'microsoft.windows.console.conpty'
$version = '1.25.261109001'
$packageSha256 = '3D77F535DF848E44225C2A8912AC844FECB23F3057732B639F3034B587496F09'
# Entry in the package -> file name next to the exe, SHA-256.
$files = @(
    @{ Entry = 'runtimes/win-x64/native/conpty.dll'; Name = 'conpty.dll'
       Sha256 = 'E971856F89748DC3B458125E9AFDD79B5E9574A7C937676116D3CBBD3B71F492' },
    @{ Entry = 'build/native/runtimes/x64/OpenConsole.exe'; Name = 'OpenConsole.exe'
       Sha256 = 'B17E48B07EF153B420F0A6E178BACD31FB4C3390E21AE746586213FC0719A775' }
)

# .NET directly: Get-FileHash is missing when Windows PowerShell inherits PowerShell 7's
# module path (a `just` recipe started from pwsh).
function Get-Sha256([string]$path) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = [System.IO.File]::OpenRead((Resolve-Path -LiteralPath $path).Path)
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '')
    } finally {
        $stream.Dispose()
        $sha.Dispose()
    }
}

function Assert-Hash([string]$path, [string]$expected) {
    $actual = Get-Sha256 $path
    if ($actual -ne $expected) { throw "conpty: $path has SHA-256 $actual, expected $expected" }
}

$cache = Join-Path $root ".local/conpty/$version"
New-Item -ItemType Directory -Force $cache | Out-Null
$package = Join-Path $cache "$id.$version.nupkg"
if (-not (Test-Path -LiteralPath $package)) {
    $url = "https://api.nuget.org/v3-flatcontainer/$id/$version/$id.$version.nupkg"
    Write-Host "conpty: downloading $url"
    $partial = "$package.partial"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $partial
    Assert-Hash $partial $packageSha256
    Move-Item -Force -LiteralPath $partial -Destination $package
}
Assert-Hash $package $packageSha256

# Extract the two entries into the cache once; checked again either way.
Add-Type -AssemblyName System.IO.Compression.FileSystem
foreach ($f in $files) {
    $extracted = Join-Path $cache $f.Name
    if (-not (Test-Path -LiteralPath $extracted)) {
        $zip = [System.IO.Compression.ZipFile]::OpenRead($package)
        try {
            $entry = $zip.Entries | Where-Object { $_.FullName -eq $f.Entry }
            if (-not $entry) { throw "conpty: $($f.Entry) is not in the package" }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $extracted, $true)
        } finally {
            $zip.Dispose()
        }
    }
    Assert-Hash $extracted $f.Sha256
}

foreach ($dir in $Destination) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    foreach ($f in $files) {
        $target = Join-Path $dir $f.Name
        $same = (Test-Path -LiteralPath $target) -and ((Get-Sha256 $target) -eq $f.Sha256)
        # A file in use by a running terminal cannot be replaced; an identical one need not be.
        if (-not $same) { Copy-Item -Force -LiteralPath (Join-Path $cache $f.Name) -Destination $target }
        Assert-Hash $target $f.Sha256
    }
    Write-Host "conpty: $version -> $dir"
}
