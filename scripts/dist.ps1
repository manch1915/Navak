# Builds the distribution folder `dist/navak-<version>/`: the release
# executables, the optional local dictation helper, Microsoft's ConPTY
# (`conpty.dll` + `OpenConsole.exe`, fetched
# from nuget.org at a pinned version and checked by SHA-256, see conpty.ps1),
# the licences of every crate compiled into them, and SHA256SUMS.
# Then checks what it built: version resources of each exe against Cargo.toml,
# and `navak.exe --version` run from the folder with NAVAK_HOME in a temp dir.
# Everything is built in a staging folder beside it; the folder of an earlier
# run is replaced only once the new one has passed every check.
#
# Usage: pwsh -File scripts/dist.ps1 [-Jobs N] [-SkipBuild] [-Version X.Y.Z] [-WithLocalDictation]
# Exit code 0 only when the build and every check pass.
#
# -Version (or NAVAK_DIST_VERSION) builds under another version than Cargo.toml
# states, for a second installer in the update test: the workspace version in
# Cargo.toml and the workspace crates' entries in Cargo.lock are rewritten for
# the build and put back byte for byte afterwards, also when the build fails.
#
# -UpdateTestKey builds the window with the `update-test-key` feature, for the
# installer's smoke test only: it trusts the throwaway key in
# NAVAK_UPDATE_TEST_PUBKEY and takes updates over plain HTTP from 127.0.0.1.
# `just dist` never passes it; such a folder carries TEST-BUILD.txt.

[CmdletBinding()]
param(
    # Parallel compile jobs; by default 1 below 4 GB of free memory, else 2.
    [int]$Jobs = 0,
    # Reuse the release executables already in the target folder.
    [switch]$SkipBuild,
    # Version to build as instead of the one in Cargo.toml.
    [string]$Version = $env:NAVAK_DIST_VERSION,
    # The smoke test's build: the window trusts the test update key (see above).
    [switch]$UpdateTestKey,
    # Ship the separate Windows microphone and whisper.cpp helper.
    [switch]$WithLocalDictation
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# --- version override -------------------------------------------------------
$script:restoreFiles = @{}
function Restore-VersionFiles {
    foreach ($path in @($script:restoreFiles.Keys)) {
        [System.IO.File]::WriteAllBytes($path, $script:restoreFiles[$path])
        Write-Host "dist: restored $(Split-Path -Leaf $path)"
    }
    $script:restoreFiles = @{}
}
# A terminating error anywhere below still puts Cargo.toml and Cargo.lock back.
trap { Restore-VersionFiles; break }

if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "dist: -Version must be X.Y.Z, got '$Version'" }
    $manifestPath = Join-Path $root 'Cargo.toml'
    $lockPath = Join-Path $root 'Cargo.lock'
    $manifest = [System.IO.File]::ReadAllText($manifestPath)
    $section = [regex]::Match($manifest, '(?ms)^\[workspace\.package\]\s*$(.*?)(?=^\[)')
    $current = [regex]::Match($section.Groups[1].Value, '(?m)^version = "([^"]+)"').Groups[1].Value
    if (-not $current) { throw 'dist: no version in [workspace.package] of Cargo.toml' }
    if ($current -ne $Version) {
        $script:restoreFiles[$manifestPath] = [System.IO.File]::ReadAllBytes($manifestPath)
        $script:restoreFiles[$lockPath] = [System.IO.File]::ReadAllBytes($lockPath)
        $body = $section.Groups[1].Value -replace "(?m)^version = `"$([regex]::Escape($current))`"", "version = `"$Version`""
        $manifest = $manifest.Substring(0, $section.Groups[1].Index) + $body +
            $manifest.Substring($section.Groups[1].Index + $section.Groups[1].Length)
        [System.IO.File]::WriteAllText($manifestPath, $manifest, [System.Text.UTF8Encoding]::new($false))
        # Workspace members are the lock entries named navak-* without a source line.
        $lock = [System.IO.File]::ReadAllText($lockPath)
        $pattern = "(?m)^(name = `"navak-[a-z0-9-]+`"\r?\nversion = )`"$([regex]::Escape($current))`"(?=\r?\n(?!source))"
        $count = [regex]::Matches($lock, $pattern).Count
        $lock = [regex]::Replace($lock, $pattern, "`${1}`"$Version`"")
        [System.IO.File]::WriteAllText($lockPath, $lock, [System.Text.UTF8Encoding]::new($false))
        Write-Host "dist: building as $Version instead of $current ($count workspace crates in Cargo.lock)"
    }
}

function Fail([string]$message) {
    Restore-VersionFiles
    Write-Host "dist: $message" -ForegroundColor Red
    exit 1
}

$coreBins = @(
    @{ Package = 'navak-cli'; Bin = 'navak' },
    @{ Package = 'navak-engine'; Bin = 'navak-engine' },
    @{ Package = 'navak-app'; Bin = 'navak-app' },
    @{ Package = 'navak-browser-host'; Bin = 'navak-browser-host' }
)
$bins = $coreBins + @(@{ Package = 'navak-plugins'; Bin = 'navak-plugin-host' })
$voiceFeatures = @()
$licenseFeatures = @('navak-plugins/wasmtime-runtime')
if ($WithLocalDictation) {
    $bins += @{ Package = 'navak-voice'; Bin = 'navak-voice' }
    $dictationFeatures = 'navak-voice/capture navak-voice/whisper'
    $voiceFeatures = @('--features', $dictationFeatures)
    $licenseFeatures += $dictationFeatures
}
# Size budgets of the executables in bytes. docs/ARCHITECTURE.md sets none
# yet; a budget added there goes here too and the table starts to judge it.
$budgets = @{}
$product = 'Navak'
$target = 'x86_64-pc-windows-msvc'

# --- version and dependency graph ------------------------------------------
$metadata = cargo metadata --format-version 1 --locked --filter-platform $target --features ($licenseFeatures -join ' ') | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { Fail 'cargo metadata failed' }
$packages = @{}
foreach ($p in $metadata.packages) { $packages[$p.id] = $p }
$cli = $metadata.packages | Where-Object { $_.name -eq 'navak-cli' -and $null -eq $_.source }
$version = $cli.version
if ($Version -and $version -ne $Version) { Fail "asked for $Version, cargo metadata says $version" }
foreach ($b in $bins) {
    $p = $metadata.packages | Where-Object { $_.name -eq $b.Package -and $null -eq $_.source }
    if ($p.version -ne $version) { Fail "$($b.Package) is $($p.version), navak-cli is $version" }
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { $metadata.target_directory }
$out = Join-Path $root "dist/navak-$version"
$stage = "$out.staging"
Write-Host "dist: Navak $version -> $out"

# --- build ------------------------------------------------------------------
if (-not $SkipBuild) {
    if ($WithLocalDictation -and (Test-Path Env:WHISPER_DONT_GENERATE_BINDINGS)) {
        Fail 'unset WHISPER_DONT_GENERATE_BINDINGS so bindgen generates the Windows ABI bindings'
    }
    if ($Jobs -le 0) {
        $freeGb = (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB
        $Jobs = if ($freeGb -lt 4) { 1 } else { 2 }
        Write-Host ("dist: {0:N1} GB free, building with -j {1}" -f $freeGb, $Jobs)
    }
    $cargoArgs = @('build', '--release', '--locked', '-j', $Jobs)
    foreach ($b in $coreBins) { $cargoArgs += @('-p', $b.Package, '--bin', $b.Bin) }
    if ($UpdateTestKey) {
        if (-not $env:NAVAK_UPDATE_TEST_PUBKEY) { Fail '-UpdateTestKey needs NAVAK_UPDATE_TEST_PUBKEY' }
        $cargoArgs += @('--features', 'navak-app/update-test-key')
        Write-Host 'dist: TEST BUILD, the window trusts the test update key'
    }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { Fail 'release build failed' }
    & cargo build --release --locked -j $Jobs -p navak-plugins --bin navak-plugin-host --features wasmtime-runtime
    if ($LASTEXITCODE -ne 0) { Fail 'plugin host build failed' }
    if ($WithLocalDictation) {
        # Keep native capture and recognition out of the other executables.
        & cargo build --release --locked --no-default-features -j $Jobs -p navak-voice --bin navak-voice @voiceFeatures
        if ($LASTEXITCODE -ne 0) { Fail 'local dictation helper build failed' }
    }
    & cargo build --release --locked --no-default-features --manifest-path prototypes/browser/Cargo.toml --target-dir $targetDir --bin navak-artifact-render --bin navak-browser -j $Jobs
    if ($LASTEXITCODE -ne 0) { Fail 'WebView2 helper build failed' }
}

# --- layout -----------------------------------------------------------------
# Only the staging folder is cleared: a failed run leaves the last good output.
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
foreach ($b in $bins) {
    $exe = Join-Path $targetDir "release/$($b.Bin).exe"
    if (-not (Test-Path $exe)) { Fail "$exe is missing" }
}
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($b in $bins) {
    Copy-Item (Join-Path $targetDir "release/$($b.Bin).exe") $stage
}
Copy-Item -LiteralPath (Join-Path $targetDir 'release/navak-artifact-render.exe') -Destination $stage
Copy-Item -LiteralPath (Join-Path $targetDir 'release/navak-browser.exe') -Destination $stage
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination $stage
Copy-Item -LiteralPath (Join-Path $root 'NOTICE') -Destination $stage
$migrationTools = New-Item -ItemType Directory -Path (Join-Path $stage 'scripts')
foreach ($helper in 'migrate-skiff-profile.py', 'windows_profile_credentials.py') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $helper) -Destination $migrationTools.FullName
}
& (Join-Path $PSScriptRoot 'artifact-lib.ps1') -Destination $stage
# The terminal's ConPTY, loaded only from beside the exe and only with the
# pinned hashes (crates/navak-win/src/pty/loader.rs).
& (Join-Path $PSScriptRoot 'conpty.ps1') $stage
foreach ($name in 'conpty.dll', 'OpenConsole.exe') {
    if (-not (Test-Path -LiteralPath (Join-Path $stage $name))) { Fail "$name is missing in $stage" }
}
if ($UpdateTestKey) {
    Set-Content -LiteralPath (Join-Path $stage 'TEST-BUILD.txt') -Encoding utf8 `
        -Value 'Test build: the window trusts a throwaway update key and plain HTTP from 127.0.0.1. Never ship it.'
}

# --- third-party licences ---------------------------------------------------
# Only what is compiled into the executables: normal dependencies of the selected
# binary crates, followed transitively. Build scripts' and tests' crates do not
# ship and are left out.
$nodes = @{}
foreach ($n in $metadata.resolve.nodes) { $nodes[$n.id] = $n }
$seen = [System.Collections.Generic.HashSet[string]]::new()
$queue = [System.Collections.Generic.Queue[string]]::new()
foreach ($b in $bins) {
    $id = ($metadata.packages | Where-Object { $_.name -eq $b.Package -and $null -eq $_.source }).id
    $queue.Enqueue($id)
}
while ($queue.Count -gt 0) {
    $id = $queue.Dequeue()
    if (-not $seen.Add($id)) { continue }
    foreach ($dep in $nodes[$id].deps) {
        $normal = $dep.dep_kinds | Where-Object { $null -eq $_.kind }
        if ($normal) { $queue.Enqueue($dep.pkg) }
    }
}
$thirdParty = $seen | ForEach-Object { $packages[$_] } | Where-Object { $null -ne $_.source } |
    Sort-Object name, version
$text = [System.Text.StringBuilder]::new()
[void]$text.AppendLine("Third-party software in $product $version")
$exeNames = ($bins | ForEach-Object { "$($_.Bin).exe" }) -join ', '
[void]$text.AppendLine("$($thirdParty.Count) crates compiled into $exeNames.")
[void]$text.AppendLine('Collected from each crate''s Cargo.toml and the licence files it ships.')
$noText = @()
foreach ($p in $thirdParty) {
    [void]$text.AppendLine()
    [void]$text.AppendLine(('=' * 78))
    [void]$text.AppendLine("$($p.name) $($p.version)")
    $license = if ($p.license) { $p.license } elseif ($p.license_file) { "see $($p.license_file)" } else { 'not stated' }
    [void]$text.AppendLine("License: $license")
    if ($p.repository) { [void]$text.AppendLine("Source: $($p.repository)") }
    $dir = Split-Path -Parent $p.manifest_path
    $files = Get-ChildItem -LiteralPath $dir -File |
        Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' } | Sort-Object Name
    if (-not $files) { $noText += "$($p.name) $($p.version)" }
    foreach ($f in $files) {
        [void]$text.AppendLine(('-' * 78))
        [void]$text.AppendLine($f.Name)
        [void]$text.AppendLine()
        [void]$text.AppendLine((Get-Content -LiteralPath $f.FullName -Raw).TrimEnd())
    }
}
if ($WithLocalDictation) {
    # The bindings declare Unlicense. The C/C++ sources they bundle have their own MIT notice.
    $ffi = @($thirdParty | Where-Object name -eq 'whisper-rs-sys')
    if ($ffi.Count -ne 1) { Fail 'local dictation requires one resolved whisper-rs-sys package' }
    $nativeLicense = Join-Path (Split-Path -Parent $ffi[0].manifest_path) 'whisper.cpp/LICENSE'
    $notice = Get-Content -LiteralPath $nativeLicense -Raw
    if ([string]::IsNullOrWhiteSpace($notice)) { Fail "empty native license: $nativeLicense" }
    [void]$text.AppendLine()
    [void]$text.AppendLine(('=' * 78))
    [void]$text.AppendLine("whisper.cpp (bundled in whisper-rs-sys $($ffi[0].version))")
    [void]$text.AppendLine('Source: https://github.com/ggml-org/whisper.cpp')
    [void]$text.AppendLine(('-' * 78))
    [void]$text.AppendLine($notice.TrimEnd())
}
# Fonts embedded into navak-app.exe: one folder per family, its licence beside it.
$fontRoot = Join-Path $root 'crates\navak-app\assets\fonts'
foreach ($family in (Get-ChildItem -LiteralPath $fontRoot -Directory | Sort-Object Name)) {
    $faces = Get-ChildItem -LiteralPath $family.FullName -Filter '*.ttf' | Sort-Object Name
    if (-not $faces) { continue }
    [void]$text.AppendLine()
    [void]$text.AppendLine(('=' * 78))
    [void]$text.AppendLine("Font: $($family.Name) ($(($faces | ForEach-Object Name) -join ', '))")
    [void]$text.AppendLine('License: OFL-1.1')
    $ofl = Join-Path $family.FullName 'OFL.txt'
    if (-not (Test-Path -LiteralPath $ofl)) { throw "font $($family.Name) ships without OFL.txt" }
    [void]$text.AppendLine(('-' * 78))
    [void]$text.AppendLine((Get-Content -LiteralPath $ofl -Raw).TrimEnd())
}
# Microsoft's ConPTY beside the executables: the package states MIT and ships
# no licence file; the text is the MIT licence of github.com/microsoft/terminal.
[void]$text.AppendLine()
[void]$text.AppendLine(('=' * 78))
[void]$text.AppendLine('Microsoft.Windows.Console.ConPTY 1.25.261109001 (conpty.dll, OpenConsole.exe)')
[void]$text.AppendLine('License: MIT')
[void]$text.AppendLine('Source: https://github.com/microsoft/terminal')
[void]$text.AppendLine(('-' * 78))
[void]$text.AppendLine(@'
MIT License

Copyright (c) Microsoft Corporation. All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'@)
$licenseFile = Join-Path $stage 'THIRD-PARTY-LICENSES.txt'
[System.IO.File]::WriteAllText($licenseFile, $text.ToString(), [System.Text.UTF8Encoding]::new($false))

# The text file also covers the native runtime distributed alongside the Rust binaries.
& cargo about generate --frozen --workspace --features ($licenseFeatures -join ' ') about.hbs -o (Join-Path $stage 'THIRD-PARTY-LICENSES.html')
if ($LASTEXITCODE -ne 0) { Fail 'cargo-about could not generate the dependency notices' }

& cargo about generate --frozen --no-default-features --manifest-path prototypes/browser/Cargo.toml --config about.toml about.hbs -o (Join-Path $stage 'Artifact-renderer-LICENSES.html')
if ($LASTEXITCODE -ne 0) { Fail 'cargo-about could not generate artifact renderer notices' }

# --- checksums --------------------------------------------------------------
$sums = Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName | ForEach-Object {
    $relative = $_.FullName.Substring($stage.Length + 1).Replace('\', '/')
    '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant(), $relative
}
[System.IO.File]::WriteAllText((Join-Path $stage 'SHA256SUMS'), (($sums -join "`n") + "`n"),
    [System.Text.UTF8Encoding]::new($false))

# --- size table -------------------------------------------------------------
# Bytes of the .rsrc section, read from the PE section table: what the icon,
# version and manifest add to each file.
function Get-ResourceBytes([string]$path) {
    $bytes = [System.IO.File]::ReadAllBytes($path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3c)
    $sections = [BitConverter]::ToUInt16($bytes, $pe + 6)
    $optional = [BitConverter]::ToUInt16($bytes, $pe + 20)
    $table = $pe + 24 + $optional
    for ($i = 0; $i -lt $sections; $i++) {
        $at = $table + 40 * $i
        $name = [System.Text.Encoding]::ASCII.GetString($bytes, $at, 8).TrimEnd([char]0)
        if ($name -eq '.rsrc') { return [BitConverter]::ToUInt32($bytes, $at + 16) }
    }
    return 0
}

$rows = foreach ($f in Get-ChildItem -LiteralPath $stage -File | Sort-Object Name) {
    $budget = $budgets[$f.Name]
    $isExe = $f.Extension -eq '.exe'
    [pscustomobject]@{
        File   = $f.Name
        Bytes  = $f.Length
        MB     = '{0:N2}' -f ($f.Length / 1MB)
        Rsrc   = if ($isExe) { Get-ResourceBytes $f.FullName } else { '' }
        Budget = if ($budget) { '{0:N2} MB' -f ($budget / 1MB) } elseif ($isExe) { 'not set' } else { '' }
        Result = if ($budget) { if ($f.Length -le $budget) { 'ok' } else { 'OVER' } } else { '' }
    }
}
$rows | Format-Table -AutoSize | Out-String | Write-Host
$exeTotal = ($rows | Where-Object { $_.File -like '*.exe' } | Measure-Object Bytes -Sum).Sum
Write-Host ('dist: executables {0:N2} MB together; {1} crates in THIRD-PARTY-LICENSES.txt' -f ($exeTotal / 1MB), $thirdParty.Count)
if ($noText) { Write-Host "dist: no licence file shipped by: $($noText -join ', ')" -ForegroundColor Yellow }

# --- checks -----------------------------------------------------------------
$failed = @()
foreach ($b in $bins) {
    $info = (Get-Item -LiteralPath (Join-Path $stage "$($b.Bin).exe")).VersionInfo
    $line = '{0}.exe: ProductName={1}; FileVersion={2}; ProductVersion={3}; CompanyName={4}; FileDescription={5}' -f `
        $b.Bin, $info.ProductName, $info.FileVersion, $info.ProductVersion, $info.CompanyName, $info.FileDescription
    Write-Host "dist: $line"
    if ($info.ProductName -ne $product) { $failed += "$($b.Bin).exe ProductName '$($info.ProductName)'" }
    if ($info.FileVersion -ne $version) { $failed += "$($b.Bin).exe FileVersion '$($info.FileVersion)'" }
    if ($info.ProductVersion -ne $version) { $failed += "$($b.Bin).exe ProductVersion '$($info.ProductVersion)'" }
    if (-not $info.CompanyName) { $failed += "$($b.Bin).exe has no CompanyName" }
    if ($b.Bin -eq 'navak-voice' -and $info.FileDescription -ne 'Navak local dictation (WASAPI and whisper.cpp)') {
        $failed += 'navak-voice.exe was built without the native capture and recognition features'
    }
}

$tempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("navak-dist-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tempHome | Out-Null
$savedHome = $env:NAVAK_HOME
try {
    $env:NAVAK_HOME = $tempHome
    Push-Location $stage
    $printed = (& (Join-Path $stage 'navak.exe') --version 2>&1 | Out-String).Trim()
    $code = $LASTEXITCODE
} finally {
    Pop-Location
    $env:NAVAK_HOME = $savedHome
    Remove-Item -Recurse -Force $tempHome -ErrorAction SilentlyContinue
}
Write-Host "dist: navak.exe --version (NAVAK_HOME in a temp dir) -> '$printed', exit $code"
if ($code -ne 0 -or $printed -ne "navak $version") { $failed += "navak.exe --version printed '$printed'" }

if ($rows | Where-Object { $_.Result -eq 'OVER' }) { $failed += 'a file is over its size budget' }
if ($failed) { Fail ("checks failed (the new build stays in $stage):`n  " + ($failed -join "`n  ")) }
Restore-VersionFiles

# --- swap -------------------------------------------------------------------
# The earlier output steps aside first and comes back if the new one cannot
# take its place.
$previous = "$out.previous"
if (Test-Path $previous) { Remove-Item -Recurse -Force $previous }
if (Test-Path $out) { Rename-Item -LiteralPath $out -NewName (Split-Path -Leaf $previous) }
try {
    Rename-Item -LiteralPath $stage -NewName (Split-Path -Leaf $out)
} catch {
    if (Test-Path $previous) { Rename-Item -LiteralPath $previous -NewName (Split-Path -Leaf $out) }
    Fail "cannot put the new build in place: $($_.Exception.Message)"
}
if (Test-Path $previous) { Remove-Item -Recurse -Force $previous }
Write-Host "dist: ok, $out" -ForegroundColor Green
