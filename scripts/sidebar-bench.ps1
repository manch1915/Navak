# Measures the session panel against a stand-in engine, never the real one.
#
#   powershell -File scripts\sidebar-bench.ps1 scroll [-Sessions 5000]
#   powershell -File scripts\sidebar-bench.ps1 idle [-Sessions 200] [-Working 10] [-Seconds 30]
#
# scroll: the window (`--bench-scroll`) scrolls the whole list down and up and
#   prints frame work and interval percentiles and its memory.
# idle:   the window stands with the list loaded and some working rows on
#   screen; the processor time it uses over -Seconds is read from outside.
#
# Both start `examples/fake_engine.exe` on a private pipe with NAVAK_HOME in a
# temporary folder, open the window without focus and without starting an
# engine, and stop both at the end. Needs release builds:
#   cargo build --release -p navak-app --bin navak-app --example fake_engine
param(
    [Parameter(Position = 0)][ValidateSet('scroll', 'idle')][string]$Mode = 'scroll',
    [int]$Sessions = 5000,
    [int]$Working = 10,
    [int]$Waiting = 2,
    [int]$Seconds = 30,
    [string]$Exe = ''
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'target\release\navak-app.exe' }
$fakeExe = Join-Path $root 'target\release\examples\fake_engine.exe'
foreach ($path in @($Exe, $fakeExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-sidebar-bench-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-sidebar-bench-$PID"
$fake = $null
$app = $null
try {
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $pipe, '--sessions', $Sessions, '--waiting', $Waiting, '--working', $Working `
        -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
    Start-Sleep -Milliseconds 500
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $arguments = @('--no-focus', '--no-engine-start', '--theme=dark')
    if ($Mode -eq 'scroll') { $arguments += '--bench-scroll' }
    $appOut = Join-Path $work 'app.out'
    $app = Start-Process -FilePath $Exe -PassThru -ArgumentList $arguments `
        -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
    $null = $app.Handle

    if ($Mode -eq 'scroll') {
        $finished = $app.WaitForExit(600000)
        Get-Content $appOut
        if (-not $finished) { throw 'the measurement did not finish in 10 minutes' }
        "exe=$Exe sessions=$Sessions"
    } else {
        # The list loads and the first frames settle.
        Start-Sleep -Seconds 8
        $app.Refresh()
        $cpuBefore = $app.TotalProcessorTime
        $wall = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Seconds $Seconds
        $app.Refresh()
        $cpu = ($app.TotalProcessorTime - $cpuBefore).TotalMilliseconds
        $elapsed = $wall.Elapsed.TotalMilliseconds
        'idle cpu_ms={0:N0} wall_ms={1:N0} pct_of_one_core={2:N2} working_set_mb={3:N1} private_mb={4:N1} sessions={5} working={6} exe={7}' -f `
            $cpu, $elapsed, (100 * $cpu / $elapsed), ($app.WorkingSet64 / 1MB), ($app.PrivateMemorySize64 / 1MB), $Sessions, $Working, $Exe
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
