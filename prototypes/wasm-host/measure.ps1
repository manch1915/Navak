#requires -Version 7.4
param(
    [ValidateRange(1, 100)][int]$Samples = 7,
    [switch]$Offline,
    [switch]$RustOnly
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This probe measures Windows x64.'
}

function Start-Probe([string]$Program, [string[]]$Arguments) {
    $info = [Diagnostics.ProcessStartInfo]::new($Program)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
    [Diagnostics.Process]::Start($info)
}

function Measure-Instance([string]$Program, [string]$Command) {
    $process = Start-Probe $Program @($Command)
    try {
        $errors = $process.StandardError.ReadToEndAsync()
        $samplesByPhase = foreach ($phase in 'before', 'resident') {
            $line = $process.StandardOutput.ReadLineAsync().WaitAsync([TimeSpan]::FromSeconds(30)).GetAwaiter().GetResult()
            if ($line -ne $phase) { throw "Expected $phase, received '$line'." }
            $process.Refresh()
            [pscustomobject]@{ private = $process.PrivateMemorySize64; working_set = $process.WorkingSet64 }
            $process.StandardInput.WriteLine('continue')
        }
        if (!$process.WaitForExit(30000)) { throw 'Memory probe timed out.' }
        if ($process.ExitCode) { throw $errors.GetAwaiter().GetResult() }
        [ordered]@{
            before_bytes = $samplesByPhase[0]
            resident_bytes = $samplesByPhase[1]
            private_delta_bytes = $samplesByPhase[1].private - $samplesByPhase[0].private
            working_set_delta_bytes = $samplesByPhase[1].working_set - $samplesByPhase[0].working_set
        }
    } finally {
        if (!$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
        $process.Dispose()
    }
}

function Measure-Cold([string]$Cli, [string]$Image) {
    $arguments = @('run', '-C', 'cache=n', '--allow-precompiled', '--invoke', 'probe', $Image)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Probe $Cli $arguments
    try {
        $errors = $process.StandardError.ReadToEndAsync()
        $output = $process.StandardOutput.ReadToEndAsync()
        if (!$process.WaitForExit(30000)) { throw 'Cold start timed out.' }
        $timer.Stop()
        if ($process.ExitCode) { throw $errors.GetAwaiter().GetResult() }
        if ($output.GetAwaiter().GetResult().Trim() -ne '42') { throw 'Unexpected guest result.' }
        $timer.Elapsed.TotalMilliseconds
    } finally {
        if (!$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
        $process.Dispose()
    }
}

function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $mid = [int][Math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { return $sorted[$mid] }
    ($sorted[$mid - 1] + $sorted[$mid]) / 2
}

$target = Join-Path $PSScriptRoot 'target'
$triple = 'x86_64-pc-windows-msvc'
$cargoTarget = Join-Path $target 'cargo'
$exe = Join-Path $cargoTarget "$triple/release/wasm-host-budget.exe"
$lock = Join-Path $PSScriptRoot 'Cargo.lock'
$run = Join-Path $target ([guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($target)

# The CLI remaps its input by name. Only this user may create or replace files
# in this new directory, and a read-only sharing handle spans every invocation.
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetAccessRuleProtection($true, $false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
    $sid, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow'))
[IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($run), $acl)

$results = [ordered]@{
    rustc = (rustc -Vv) -join "`n"
    os = [Environment]::OSVersion.VersionString
    cpu = $env:PROCESSOR_IDENTIFIER
    target = $triple
    wasmtime_crate = '51.0.2'
    exe_bytes = [ordered]@{}
    exe_delta_bytes = [ordered]@{}
    memory_bytes = [ordered]@{}
}
$resultsPath = Join-Path $run 'results.json'
Write-Host "Measurements: $resultsPath"
Push-Location $PSScriptRoot
try {
    $cargoOptions = @()
    if ($Offline) { $cargoOptions += '--offline' }
    $results.lock_sha256 = (Get-FileHash -LiteralPath $lock).Hash
    foreach ($variant in 'baseline', 'runtime', 'compiler') {
        $features = @()
        if ($variant -ne 'baseline') { $features = @('--features', $variant) }
        & cargo build --release --locked --no-default-features --target $triple --target-dir $cargoTarget -j 1 @features @cargoOptions
        if ($LASTEXITCODE) { throw "Build failed for $variant." }
        & $exe size
        if ($LASTEXITCODE) { throw "Startup failed for $variant." }
        $size = (Get-Item -LiteralPath $exe).Length
        $results.exe_bytes[$variant] = $size
        $delta = $size - $results.exe_bytes.baseline
        $results.exe_delta_bytes[$variant] = $delta
        Write-Host "$variant exe: $size bytes (+$delta)"
        if ($variant -eq 'runtime') { continue }
        $mode = if ($variant -eq 'compiler') { 'memory' } else { 'control' }
        $rows = @(for ($i = 0; $i -lt $Samples; $i++) { Measure-Instance $exe $mode })
        $results.memory_bytes[$mode] = [ordered]@{
            samples = $rows
            median_private_delta = Get-Median ($rows | ForEach-Object { $_.private_delta_bytes })
            median_working_set_delta = Get-Median ($rows | ForEach-Object { $_.working_set_delta_bytes })
        }
        Write-Host "$mode median delta (bytes): private $($results.memory_bytes[$mode].median_private_delta), working set $($results.memory_bytes[$mode].median_working_set_delta)"
    }
    if (!$RustOnly) {
        $cli = (Get-Command wasmtime.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
        $version = & $cli --version
        if ($LASTEXITCODE -or $version -notmatch '^wasmtime 51\.0\.2(?:\s|$)') {
            throw "Expected the official Wasmtime CLI 51.0.2, found '$version'."
        }
        $results.cli = $version
        $fixture = Join-Path $run 'guest.wasm'
        $image = Join-Path $run 'guest.cwasm'
        $hex = & $exe fixture
        if ($LASTEXITCODE) { throw 'Could not emit the fixed fixture.' }
        [IO.File]::WriteAllBytes($fixture, [Convert]::FromHexString($hex))
        & $cli compile -C cache=n -o $image $fixture
        if ($LASTEXITCODE) { throw 'Wasmtime could not compile the fixed fixture.' }
        $guard = [IO.File]::Open($image, 'Open', 'Read', 'Read')
        try {
            $results.cwasm_bytes = $guard.Length
            $results.cwasm_sha256 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($guard))
            $times = @(for ($i = 0; $i -lt $Samples; $i++) { Measure-Cold $cli $image })
            $results.fresh_cli_ms = [ordered]@{ samples = $times; median = Get-Median $times }
            Write-Host "Fresh CLI process with .cwasm, median: $($results.fresh_cli_ms.median) ms"
        } finally { $guard.Dispose() }
    }
} finally {
    Pop-Location
    $results | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $resultsPath -Encoding utf8
}
