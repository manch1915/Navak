# Measures the session feed against a stand-in engine, never the real one.
#
#   powershell -File scripts\feed-bench.ps1 bench [-Rows 10000] [-StreamHz 50]
#   powershell -File scripts\feed-bench.ps1 idle [-Rows 10000] [-Seconds 30]
#   pwsh -File scripts\feed-bench.ps1 mask -Exe <release\navak-app.exe>
# mask: identical 100 KiB transcripts, with zero then 50 known values.
# Reports warm render work per frame after 60 settling frames, and the
# difference in p50 and p95. Both binaries must be from the same build.
#
# bench: the window opens the feed of a session with -Rows rows
#   (`--act=pick:…`, `--bench-feed`), scrolls up through its whole history
#   (pages load on the way), down to the end, follows a stream of -StreamHz
#   events a second, then switches to another session; it prints frame work
#   and interval percentiles per phase and its memory with the feed open and
#   after the switch.
# -Code: the engine makes code-rich transcripts (`--feed-code 1`): a code
#   block of 50-200 lines in every answer (every fifth row), one of 2,000
#   lines, every kind of tool card.
# -Media: the engine puts diffs and pictures in (`--feed-media 1`): every
#   edit card is opened as it comes (one edits 5,000 lines), user messages
#   carry a 4000x3000 JPEG of about 5 MB and other pictures; after the
#   scroll down the window makes -Passes more trips up and down (2 keeps
#   10,000 rows within -TimeoutSeconds). The peak of private memory is read
#   from outside every 100 ms. The engine gives the pictures as files the
#   window reads from disk (protocol 1.10); -ImageBytes makes it refuse
#   files, so the window takes them as base64 bytes as from an older engine.
# A bench that runs past -TimeoutSeconds is stopped; what it printed so far
# and the peak are still shown.
# idle: the feed of a session with -Rows rows stands open without a stream;
#   the processor time the window uses over -Seconds is read from outside.
#
# Both start `examples/fake_engine.exe` on a private pipe with NAVAK_HOME in a
# temporary folder, open the window without focus and without starting an
# engine, and stop both at the end. Needs release builds:
#   cargo build --release -p navak-app --bin navak-app --example fake_engine
param(
    [Parameter(Position = 0)][ValidateSet('bench', 'idle', 'mask')][string]$Mode = 'bench',
    [int]$Rows = 10000,
    [int]$StreamHz = 50,
    [int]$Seconds = 30,
    [string]$Pick = 'Ревью',
    [switch]$Code,
    [switch]$Media,
    [int]$Passes = 2,
    [switch]$ImageBytes,
    [string]$Exe = '',
    [int]$TimeoutSeconds = 900
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'target\release\navak-app.exe' }
$fakeExe = Join-Path $root 'target\release\examples\fake_engine.exe'
if ($Mode -eq 'mask') {
    $fakeExe = Join-Path (Split-Path -Parent (Resolve-Path -LiteralPath $Exe)) 'examples\fake_engine.exe'
}
foreach ($path in @($Exe, $fakeExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

function Invoke-FeedRun([int]$MaskValues) {
    $run = "navak-feed-bench-$([Guid]::NewGuid().ToString('N'))"
    $work = Join-Path ([IO.Path]::GetTempPath()) $run
    New-Item -ItemType Directory $work | Out-Null
    $pipe = "\\.\pipe\$run"
    $fake = $null
    $app = $null
    try {
        $hz = if ($Mode -eq 'bench') { $StreamHz } else { 0 }
        $codeFlag = if ($Code) { 1 } else { 0 }
        $mediaFlag = if ($Media) { 1 } else { 0 }
        $fileFlag = if ($ImageBytes) { 0 } else { 1 }
        # Before the engine starts: it keeps its pictures under NAVAK_HOME, and
        # the window reads them only from there.
        $env:NAVAK_HOME = Join-Path $work 'home'
        $fakeArgs = @($pipe, '--sessions', 40, '--waiting', 3, '--working', 4, '--feed-rows', $Rows, '--stream-hz', $hz, '--feed-code', $codeFlag, '--feed-media', $mediaFlag, '--image-file', $fileFlag)
        if ($Mode -eq 'mask') {
            $fakeArgs += '--mask-values', $MaskValues
            $env:NAVAK_BENCH_MASK_VALUES = "$MaskValues"
        }
        $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
            -ArgumentList $fakeArgs `
            -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
        # The photo of -Media is made before the engine listens.
        Start-Sleep -Milliseconds $(if ($Media) { 4000 } else { 500 })
        $env:NAVAK_PIPE = $pipe
        if ($Media) {
            $env:NAVAK_BENCH_PASSES = $Passes
            $env:NAVAK_BENCH_OPEN_EDITS = 1
        }
        $arguments = @('--no-focus', '--no-engine-start', '--theme=dark', "`"--act=pick:$Pick`"")
        if ($Mode -ne 'idle') { $arguments += '--bench-feed' }
        $appOut = Join-Path $work 'app.out'
        $app = Start-Process -FilePath $Exe -PassThru -ArgumentList $arguments `
            -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
        $null = $app.Handle

        if ($Mode -ne 'idle') {
            $peak = 0
            $clock = [Diagnostics.Stopwatch]::StartNew()
            while (-not $app.HasExited -and $clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
                $app.Refresh()
                try { $peak = [Math]::Max($peak, $app.PrivateMemorySize64) } catch { }
                Start-Sleep -Milliseconds 100
            }
            $finished = $app.HasExited
            $lines = @(Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match '^(BENCH|RESULT|MEMORY|OWNERS)' })
            $lines
            'PEAK private_mb={0:N1}' -f ($peak / 1MB)
            if (-not $finished) { throw "the measurement did not finish in $TimeoutSeconds s" }
            if ($Mode -eq 'mask') {
                if ($app.ExitCode -ne 0 -or $lines -notcontains "BENCH mask_verified bytes=102400 distinct=$MaskValues warm_recomputes=0 frames=180") {
                    throw "mask scene with $MaskValues known values was not verified"
                }
                return
            }
            "exe=$Exe rows=$Rows stream_hz=$StreamHz code=$($Code.IsPresent) media=$($Media.IsPresent) passes=$Passes image_bytes=$($ImageBytes.IsPresent)"
        } else {
            # The feed opens and the first frames settle.
            Start-Sleep -Seconds 10
            $app.Refresh()
            $cpuBefore = $app.TotalProcessorTime
            $wall = [Diagnostics.Stopwatch]::StartNew()
            Start-Sleep -Seconds $Seconds
            $app.Refresh()
            $cpu = ($app.TotalProcessorTime - $cpuBefore).TotalMilliseconds
            $elapsed = $wall.Elapsed.TotalMilliseconds
            'idle cpu_ms={0:N0} wall_ms={1:N0} pct_of_one_core={2:N2} working_set_mb={3:N1} private_mb={4:N1} rows={5} exe={6}' -f `
                $cpu, $elapsed, (100 * $cpu / $elapsed), ($app.WorkingSet64 / 1MB), ($app.PrivateMemorySize64 / 1MB), $Rows, $Exe
        }
    } finally {
        if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
        if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
        Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_BENCH_PASSES, Env:NAVAK_BENCH_OPEN_EDITS, Env:NAVAK_BENCH_MASK_VALUES -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 300
        if ((Resolve-Path -LiteralPath $work).Path -eq [IO.Path]::GetFullPath((Join-Path ([IO.Path]::GetTempPath()) $run))) {
            Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if ($Mode -eq 'mask') {
    if ($Code -or $Media -or $ImageBytes) { throw 'mask uses one fixed transcript' }
    $head = git -C $root rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'could not identify benchmark checkout' }
    "checkout=$head"
    foreach ($binary in @($Exe, $fakeExe)) {
        $file = Get-FileHash -Algorithm SHA256 -LiteralPath $binary
        "binary=$($file.Path) sha256=$($file.Hash)"
    }
    $culture = [Globalization.CultureInfo]::InvariantCulture
    foreach ($count in @(0, 50)) {
        "BENCH mask_values=$count"
        $result = @(Invoke-FeedRun $count)
        $result
        $stats = @($result -cmatch '^RESULT mask_warm_work_n=180 ')
        if ($stats.Count -ne 1 -or $stats[0] -notmatch 'mask_warm_work_p50=([\d.]+) mask_warm_work_p95=([\d.]+)') {
            throw "missing warm frame statistics for $count known values"
        }
        $p50 = [double]::Parse($Matches[1], $culture)
        $p95 = [double]::Parse($Matches[2], $culture)
        if ($count -eq 0) { $base50 = $p50; $base95 = $p95 }
    }
    [string]::Format($culture, 'RESULT mask_warm_delta_ms p50={0:F2} p95={1:F2}', ($p50 - $base50), ($p95 - $base95))
} else {
    Invoke-FeedRun 0
}
