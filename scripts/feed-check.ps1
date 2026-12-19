# Opens a session's feed against a stand-in engine, runs steps on it and
# prints the feed's state after each, optionally photographing the window.
#
#   powershell -File scripts\feed-check.ps1 -Pick Ревью -Steps top,latest,card:-1,dump [-Rows 2000] [-StreamHz 50] [-Shot out.png]
#
# Starts `examples/fake_engine.exe` with -Sessions sessions whose transcripts
# have about -Rows rows each, streaming -StreamHz events a second into the
# session opened last; opens the window with `--act=pick:<Pick>` (which opens
# the feed) and `--feed-act=<Steps>` (no focus, no engine start); prints its
# FEED lines; takes the picture once all steps ran; stops both.
param(
    [Parameter(Mandatory)][string]$Pick,
    [string]$Steps = 'dump',
    [int]$Rows = 60,
    [int]$StreamHz = 0,
    [int]$Sessions = 40,
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [int]$Seconds = 180,
    [string]$FakeArgs = ''
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\$Profile\navak-app.exe"
$fakeExe = Join-Path $root "target\$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-feed-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-feed-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList (@($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--feed-rows', $Rows, '--stream-hz', $StreamHz) + ($FakeArgs -split ' ' | Where-Object { $_ })) `
        -RedirectStandardOutput (Join-Path $work 'fake.out')
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    # Without steps (-Steps '') the window only opens the session: for states
    # with no rows, such as an error, the picture follows the panel's steps.
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"")
    $marker = 'ACT done'
    if ($Steps) { $arguments += "`"--feed-act=$Steps`""; $marker = 'FEED done' }
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern $marker -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    Get-Content $out -Encoding UTF8 | Where-Object { $_ -like 'FEED*' -or $_ -like 'ACT*' }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
