# Run against the three executables that would sit next to one another in a Windows package.
# Invoke in its own pwsh process. Only the installed-preview integration tests are selected.
param(
    [ValidateRange(1, 32)][int]$Jobs = 1, [switch]$Offline, [switch]$ReviewOnly,
    [switch]$PrepareOwner, [ValidatePattern('\A[a-fA-F0-9]{32}\z')][string]$ResumeId
)
$ErrorActionPreference = 'Stop'
$modes = [int]$ReviewOnly.IsPresent + [int]$PrepareOwner.IsPresent + [int][bool]$ResumeId
if ($modes -gt 1) { throw 'Select one of -ReviewOnly, -PrepareOwner or -ResumeId' }
if (-not $modes) {
    [Console]::Error.WriteLine('Positive preview checks incomplete. Use -ReviewOnly for the pending card, -PrepareOwner for manual owner review, or -ResumeId for a retained approved fixture.')
    exit 3
}
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location -LiteralPath $root
. (Join-Path $PSScriptRoot 'installed-preview-files.ps1')
$runId = if ($ResumeId) { $ResumeId.ToLowerInvariant() } else { [guid]::NewGuid().ToString('N') }
$runParent = [IO.Path]::TrimEndingDirectorySeparator((Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName)
$run = Join-Path $runParent "navak-preview-$runId"
$local = Get-PreviewChild $root '.local' $true
if (-not $local -and -not $ResumeId) { $local = New-Item -ItemType Directory -Path (Join-Path $root '.local') }
if (-not $local) { throw 'No retained approved preview fixture with this ID' }
$parent = Get-PreviewChild $local.FullName 'preview-test' $true
if (-not $parent -and -not $ResumeId) { $parent = New-Item -ItemType Directory -Path (Join-Path $local.FullName 'preview-test') }
if (-not $parent) { throw 'No retained approved preview fixture with this ID' }
$caseParent = $parent.FullName
$caseDir = Join-Path $caseParent $runId
$receipt = Join-Path $caseDir 'reviewed-fixture.json'
if ($ResumeId) {
    if (-not (Test-Path -LiteralPath $receipt -PathType Leaf) -or -not (Test-Path -LiteralPath $run -PathType Container)) {
        throw 'No retained approved preview fixture with this ID'
    }
} else {
    $null = New-Item -ItemType Directory -Path $run
    $null = New-Item -ItemType Directory -Path $caseDir
}
foreach ($path in @($run, $caseDir, $receipt, (Join-Path $caseDir 'package'), (Join-Path $caseDir 'stand.lock'))) {
    if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected redirected preview fixture'
    }
}
Add-Type @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class NavakPreviewFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [StructLayout(LayoutKind.Sequential)]
    private struct FileIdInfo { public ulong Volume, Low, High; }
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle, int infoClass, out FileIdInfo info, uint size);
    public static string DatabaseId(string path) {
        using (var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite)) {
            const int FileIdInfoClass = 18;
            FileIdInfo id;
            if (!GetFileInformationByHandleEx(stream.SafeFileHandle, FileIdInfoClass, out id, 24))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return String.Format("{0:x16}-{1:x16}-{2:x16}", id.Volume, id.Low, id.High);
        }
    }
}
'@

function Get-FixtureReceipt {
    # SQLite may checkpoint between phases. Pin the file itself and let the engine verify the live decision.
    # The Windows process profile is independent of the approved project and may be rebuilt on a retry.
    foreach ($relative in '.', 'home', 'home/config', 'home/data', 'local', 'local/preview-project',
        'local/preview-project/.navak', 'home/data/navak.db', 'home/config/config.toml', 'home/session-id',
        'local/preview-project/.navak/launch.toml', 'local/preview-project/fake_dev_server.exe',
        'user', 'fixture-cli', 'fixture-codex') {
        $item = Get-Item -LiteralPath (Join-Path $run $relative) -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected redirected fixture path' }
    }
    foreach ($relative in 'user/AppData', 'user/AppData/Local', 'user/AppData/Roaming', 'user/AppData/Local/Temp') {
        $path = Join-Path $run $relative
        if (Test-Path -LiteralPath $path) {
            $null = Get-PreviewChild (Split-Path -Parent $path) (Split-Path -Leaf $path) $true
        }
    }
    $fields = [ordered]@{
        id = $runId
        run = $run
        database = [NavakPreviewFront]::DatabaseId((Join-Path $run 'home/data/navak.db'))
    }
    foreach ($relative in 'home/config/config.toml', 'home/session-id', 'local/preview-project/.navak/launch.toml', 'local/preview-project/fake_dev_server.exe') {
        $fields[$relative] = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $run $relative)).Hash
    }
    $fields | ConvertTo-Json -Compress
}

function Get-OrCreatePreviewDirectory([string]$Parent, [string]$Name) {
    $entry = Get-PreviewChild $Parent $Name $true
    if (-not $entry) {
        $null = New-Item -ItemType Directory -Path (Join-Path $Parent $Name)
        $entry = Get-PreviewChild $Parent $Name $true
    }
    if (-not $entry) { throw "Missing preview fixture directory: $Name" }
    $entry.FullName
}
# The mutex also covers the interval after the in-directory handle closes, until its directory is removed.
$mutex = [Threading.Mutex]::new($false, "Local\NavakInstalledPreview-$runId")
$ownsMutex = $false
$gate = $null
$retained = $false
$removeCase = $false
$finished = $false
try {
    try { $ownsMutex = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $ownsMutex = $true }
    if (-not $ownsMutex) { throw 'Another check is using this preview fixture' }
    if ($ResumeId) {
        $prior = Get-PreviewChild $caseDir 'reviewed-fixture.json' $false
        if (-not $prior) { throw 'No published receipt for this preview fixture' }
        $expectedReceipt = [IO.File]::ReadAllText($prior.FullName)
        if ((Get-FixtureReceipt) -cne $expectedReceipt) { throw 'The retained preview profile, database or fixture has changed' }
        $retained = $true
    }
    $lock = Get-PreviewChild $caseDir 'stand.lock' $false
    if ($lock -and (-not $ResumeId -or $lock.Length -ne 0)) { throw 'Unexpected preview fixture lock' }
    $gate = [IO.FileStream]::new((Join-Path $caseDir 'stand.lock'), 'OpenOrCreate', 'ReadWrite', 'None', 4096, [IO.FileOptions]::DeleteOnClose)
    $null = @(Get-IdlePreviewBinaries $caseParent $runId)
    $package = [IO.Directory]::CreateDirectory((Join-Path $caseDir 'package')).FullName
    $env:NAVAK_TEST_OFFSCREEN = '1'
    $env:NAVAK_PREVIEW_TEST_RUN = $run
    $env:NAVAK_SECRET_PREFIX = "NavakTest/installed-preview/$runId/"
    $env:NAVAK_HOME = Get-OrCreatePreviewDirectory $run 'home'
    # The command approved in Outbox names this project path, including on an older stand.
    $null = Get-OrCreatePreviewDirectory $run 'local'
    if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
    if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
    $env:USERPROFILE = Get-OrCreatePreviewDirectory $run 'user'
    $profileData = Get-OrCreatePreviewDirectory $env:USERPROFILE 'AppData'
    $env:LOCALAPPDATA = Get-OrCreatePreviewDirectory $profileData 'Local'
    $env:APPDATA = Get-OrCreatePreviewDirectory $profileData 'Roaming'
    $env:TEMP = Get-OrCreatePreviewDirectory $env:LOCALAPPDATA 'Temp'
    $env:TMP = $env:TEMP
    $env:CLAUDE_CONFIG_DIR = Get-OrCreatePreviewDirectory $run 'fixture-cli'
    [Environment]::SetEnvironmentVariable('CODEX_HOME', (Get-OrCreatePreviewDirectory $run 'fixture-codex'), 'Process')
    $target = if ($env:CARGO_TARGET_DIR) { [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) } else { Join-Path $root 'target' }
    $helperTarget = Join-Path $target 'preview-helper'
    $buildFlags = @('--locked', '-j', $Jobs)
    if ($Offline) { $buildFlags += '--offline' }

    & cargo build @buildFlags --workspace --bins --examples --target-dir $target
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    & cargo build @buildFlags --manifest-path prototypes/browser/Cargo.toml --no-default-features --release --target-dir $helperTarget --bin navak-browser
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $messages = & cargo test @buildFlags -p navak-engine --test it --target-dir $target --no-run --message-format=json
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $client = $messages | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'it' -and $_.executable } |
        Select-Object -Last 1 -ExpandProperty executable
    if (-not $client) { throw 'Missing integration test executable' }
    foreach ($name in 'navak-engine.exe','navak-app.exe') {
        Copy-Item -LiteralPath (Join-Path $target "debug/$name") -Destination $package
    }
    Copy-Item -LiteralPath (Join-Path $helperTarget 'release/navak-browser.exe') -Destination $package
    $env:NAVAK_MEASURE_ENGINE = Join-Path $package 'navak-engine.exe'
    if ($PrepareOwner) {
        Write-Host 'В тестовом окне откройте сессию LocalPreviewFixture и панель «Браузер». Запросите проверку конфигурации Fixture. В «Исходящих» проверьте команду fake_dev_server.exe и примите решение. Затем закройте окно. Одобренный сервер запустит сквозной тест.'
        $env:NAVAK_PREVIEW_MANUAL_REVIEW = '1'
        try {
            $preparation = & $client 'preview_window::prepare_owner_review_of_installed_fixture' --exact --ignored --test-threads=1
            $code = $LASTEXITCODE
            $preparation
            if ($code -or -not ($preparation -match '^test result: ok\. 1 passed;')) {
                throw 'Positive preview checks incomplete. The fixture did not finish manual preparation with owner approval.'
            }
            $expectedReceipt = Get-FixtureReceipt
            Publish-PreviewReceipt $caseParent $runId $expectedReceipt
            $retained = $true
            Write-Host "Approved fixture ID: $runId"
        } finally {
            Remove-Item Env:NAVAK_PREVIEW_MANUAL_REVIEW
        }
    }
    $cases = if ($ReviewOnly) {
        'preview_window::installed_review_waits_for_owner_without_starting_server'
    } else {
        'preview_window::installed_window_shows_its_local_page_and_hides_it_for_the_command_palette'
        'preview_window::installed_window_records_only_frames_explicitly_added_by_the_owner'
        'preview_window::installed_window_explains_why_a_debugging_marker_kept_the_page_closed'
    }
    foreach ($caseName in $cases) {
        if (-not $ReviewOnly -and (Get-FixtureReceipt) -cne $expectedReceipt) {
            throw 'The owner-reviewed fixture changed before the next phase'
        }
        $frontBefore = [NavakPreviewFront]::GetForegroundWindow()
        $result = & $client $caseName --exact --ignored --test-threads=1
        $code = $LASTEXITCODE
        $frontAfter = [NavakPreviewFront]::GetForegroundWindow()
        $result
        if ($frontBefore -ne $frontAfter) { throw "The foreground window changed during $caseName" }
        if ($code) { exit $code }
        if (-not ($result -match '^test result: ok\. 1 passed;')) { throw "Expected one completed scenario for $caseName" }
    }
    $finished = $true
} finally {
    try {
        if ($gate) {
            if ($retained) {
                $ownedReceipt = Get-PreviewChild $caseDir 'reviewed-fixture.json' $false
                if (-not $ownedReceipt -or [IO.File]::ReadAllText($ownedReceipt.FullName) -cne $expectedReceipt -or (Get-FixtureReceipt) -cne $expectedReceipt) {
                    throw 'The approved fixture no longer matches its receipt. Its files were left untouched.'
                }
            }
            if ($retained -and -not $finished) {
                try { $null = @(Get-IdlePreviewBinaries $caseParent $runId) }
                catch { Write-Warning $_.Exception.Message }
                Write-Host "Approved fixture retained for an offscreen retry: -ResumeId $runId"
            } else {
                try {
                    Remove-PreviewPackage $caseParent $runId
                } catch {
                    if ($retained) { Write-Host "Package cleanup is blocked; the approved profile remains available: -ResumeId $runId" }
                    throw
                }
                Remove-PreviewData $runParent $runId
                if ($retained) { Remove-Item -LiteralPath $ownedReceipt.FullName }
                $removeCase = $true
            }
        }
    } finally {
        try {
            if ($gate) { $gate.Dispose() }
            if ($removeCase) { Remove-EmptyPreviewDirectory $caseParent $runId }
        } finally {
            if ($ownsMutex) { $mutex.ReleaseMutex() }
            $mutex.Dispose()
        }
    }
}
