# Opens the resource panel against a stand-in engine and drives it from the
# keyboard: nothing is asked while the panel is closed, snapshots come at
# most every 2 s while it is open, a group opens to its processes, the order
# changes, a session is put to sleep, a kill is cancelled from its
# confirmation (focus starts on "Cancel") and then confirmed; after the
# panel closes nothing is asked any more. Fails (throws) when an
# expectation is missed, when snapshots came faster than the budget, or
# when the engine saw other actions than the steps make.
#
#   pwsh -File scripts\resources-check.ps1 [-Theme dark|light] [-Shot out.png]
#       [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#
# Starts `examples/fake_engine.exe` (`RES` lines name sessions only), opens
# the window with `--act=pick:<Pick>` and `--panel-act=<Steps>`, no focus,
# no engine start; prints the window's PANEL lines and the engine's RES
# lines; stops both. With -Shot the steps stop with the kill confirmation
# open.
param(
    [string]$Pick = 'Ревью',
    [string]$Steps = '',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$Seconds = 180
)

$panelSteps = @(
    # Closed: about 3 s pass without a single snapshot.
    'until:mcp=ready', 'wait:180', 'expect:polls=0', 'expect:open=-', 'dump',
    'key:ctrl-alt-u', 'until:fresh=fresh', 'expect:open=resources', 'expect:focus=panel', 'dump',
    # Open for a while: the script checks the rate from the times printed.
    'wait:360', 'dump',
    'session', 'key:right', 'expect:confirming=false', 'dump',
    # `expect:` checks the next printed line: each ends with `dump`.
    'key:o', 'expect:sort=cpu', 'dump', 'key:o', 'expect:sort=processes', 'dump', 'key:o', 'expect:sort=memory', 'dump',
    'session', 'key:z', 'until:res_outcome=slept', 'dump',
    # The slept session leaves the next snapshot.
    'wait:200', 'session', 'key:delete', 'until:confirming=true', 'expect:focus=confirm', 'expect:confirm_on=cancel', 'dump'
)
$afterShot = @(
    # Cancelled: the last action is still the sleep, no kill went out.
    'key:enter', 'until:confirming=false', 'expect:res_running=-', 'expect:res_outcome=slept', 'expect:focus=panel', 'dump',
    'key:delete', 'until:confirming=true', 'key:tab', 'expect:confirm_on=kill', 'dump',
    'key:enter', 'until:res_outcome=killed(killed)', 'expect:focus=panel', 'dump',
    'key:escape', 'until:open=-', 'dump',
    # Closed again: no snapshot is asked any more.
    'wait:240', 'dump',
    'quit'
)
if (-not $Steps) {
    if ($Shot) { $Steps = ($panelSteps -join ',') }
    else { $Steps = (($panelSteps + $afterShot) -join ',') }
}

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
$fakeExe = Join-Path $TargetDir "$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

function Field([string]$line, [string]$key) {
    if ($line -match "(?:^| )$key=([^ ]*)") { return $Matches[1] }
    return $null
}

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-resources-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-resources-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 6)
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--panel-act=$Steps`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'PANEL done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $panelLines = @($lines | Where-Object { $_ -like 'PANEL*' })
    $panelLines
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'RES*' })
    $engineLines | Where-Object { $_ -like 'RES op=*' }
    $failedLine = $lines | Where-Object { $_ -like 'PANEL failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no PANEL failed= line' }
    $failed = [int]($failedLine -replace '^PANEL failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }

    # The rate: from the first line with the panel open to the last one,
    # at most one snapshot per 2 s (plus the one on opening).
    $open = @($panelLines | Where-Object { (Field $_ 'open') -eq 'resources' -and (Field $_ 'at') })
    if ($open.Count -lt 2) { throw 'too few lines with the panel open' }
    $first = $open[0]; $last = $open[-1]
    $spanMs = [int64](Field $last 'at') - [int64](Field $first 'at')
    $polls = [int](Field $last 'polls') - [int](Field $first 'polls') + 1
    $allowed = [math]::Floor($spanMs / 2000) + 1
    "rate: $polls snapshot(s) in $spanMs ms, at most $allowed allowed"
    if ($polls -gt $allowed) { throw "snapshots came faster than every 2 s: $polls in $spanMs ms" }
    if ($polls -lt 2) { throw "the open panel did not refresh: $polls snapshot(s) in $spanMs ms" }

    if (-not $Shot) {
        # Closed again: the count did not move.
        $lastOpen = [array]::LastIndexOf($panelLines, $last)
        $closed = @($panelLines[($lastOpen + 1)..($panelLines.Count - 1)] | Where-Object { (Field $_ 'open') -eq '-' -and (Field $_ 'polls') })
        if ($closed.Count -lt 2) { throw 'too few lines after the panel closed' }
        $atClose = [int](Field $closed[0] 'polls'); $atEnd = [int](Field $closed[-1] 'polls')
        if ($atEnd -ne $atClose) { throw "snapshots were asked with the panel closed: $atClose then $atEnd" }
        $snapshots = @($engineLines | Where-Object { $_ -like 'RES snapshot*' }).Count
        if ($snapshots -ne $atEnd) { throw "the engine took $snapshots snapshot(s), the window asked $atEnd" }
        $expected = [ordered]@{ 'RES op=sleep session=* had_process=true' = 1; 'RES op=kill session=* had_process=true' = 1 }
        foreach ($pattern in $expected.Keys) {
            $count = @($engineLines | Where-Object { $_ -like $pattern }).Count
            if ($count -ne $expected[$pattern]) { throw "the engine saw '$pattern' $count time(s), expected $($expected[$pattern])" }
        }
        $actions = @($engineLines | Where-Object { $_ -like 'RES op=*' }).Count
        if ($actions -ne 2) { throw "the engine saw $actions actions, expected 2 (a cancelled kill must send nothing)" }
        "CHECK ok snapshots=$snapshots actions=2"
    } else {
        "CHECK ok shot=$Shot"
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
