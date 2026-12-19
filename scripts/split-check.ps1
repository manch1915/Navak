# Drives the split window against a stand-in engine and checks it end to
# end, or photographs it, or measures four feeds at once. Never touches the
# real engine.
#
#   pwsh -File scripts\split-check.ps1 [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#   pwsh -File scripts\split-check.ps1 -Shot <folder>
#   pwsh -File scripts\split-check.ps1 -Bench [-Rows 10000] [-StreamHz 200]
#
# Check (the default): the window opens a session with a question, opens the
# session with permission requests beside it, then two more (four panes);
# with the focus back in pane 1 it presses "allow" on pane 2's card from code
# and the window must hold it back (`held_back=1`, the engine gets nothing);
# after `Alt+2` the card's own `Enter` answers it (the engine gets exactly
# that one answer); the palette brings pane 3 to the front; `Ctrl+W` closes
# it; the first row's divider moves. Then the window starts again in the same
# NAVAK_HOME: the same three panes must come back, and `Ctrl+Shift+\` leaves
# the split. Prints `CHECK ok` or throws.
#
# -Shot <folder>: two panes side by side and the 2x2 grid, dark and light
# theme: split-2-dark.png, split-4-dark.png, split-2-light.png,
# split-4-light.png.
#
# -Bench: four panes (-Panes; 1 for the same without a split) of -Rows rows each, the engine streaming -StreamHz
# events a second into the four in turn (`--stream-targets 4`); the window
# loads every feed's whole history, follows the stream, rests, and prints
# frame work and memory (`navak_app::split::bench`); the peak of private
# memory is also read from outside every 100 ms.
#
# Starts `examples/fake_engine.exe` on a pipe of its own with NAVAK_HOME in a
# temporary folder (the window keeps its layout there), opens the window
# without focus and without starting an engine, stops both at the end.
param(
    [string]$Shot = '',
    [switch]$Bench,
    [int]$Rows = 10000,
    [int]$StreamHz = 200,
    [int]$Panes = 4,
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$Seconds = 240
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
$fakeExe = Join-Path $TargetDir "$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-split-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-split-check-$PID"
$fake = $null
$app = $null

# Runs the window once with `--split-act=<steps>`; returns its output lines.
# With -Shots, photographs the window after each `dump` step into them.
function Invoke-Window([string[]]$Steps, [string]$Theme = 'dark', [string[]]$Shots = @(), [string[]]$Extra = @()) {
    $out = Join-Path $work "app-$([guid]::NewGuid().ToString('N')).out"
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--split-act=$($Steps -join ',')`"") + $Extra
    $script:app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    $taken = 0
    while (-not $script:app.HasExited) {
        if ((Get-Date) -gt $deadline) { if (Test-Path $out) { Get-Content $out -Encoding UTF8 }; throw "the steps did not finish in $Seconds s" }
        if ($taken -lt $Shots.Count -and (Test-Path $out)) {
            $dumps = @(Select-String -Path $out -Pattern 'SPLIT step=dump' -Encoding UTF8).Count
            if ($dumps -gt $taken) {
                Start-Sleep -Milliseconds 1500
                & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $script:app.Id -Out $Shots[$taken]
                $taken += 1
            }
        }
        Start-Sleep -Milliseconds 200
    }
    $lines = @(Get-Content $out -Encoding UTF8)
    $lines | Where-Object { $_ -like 'SPLIT*' }
    $failedLine = $lines | Where-Object { $_ -like 'SPLIT failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no SPLIT failed= line' }
    $failed = [int]($failedLine -replace '^SPLIT failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if ($taken -lt $Shots.Count) { throw "took $taken of $($Shots.Count) pictures" }
    $script:lastLines = $lines
}

function Get-Field([string]$Line, [string]$Key) {
    if ($Line -match "(^| )$Key=(\S+)") { return $Matches[2] }
    return $null
}

try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4)
    if ($Bench) {
        $fakeArguments += @('--feed-rows', $Rows, '--stream-hz', $StreamHz, '--stream-targets', $Panes)
    } else {
        $fakeArguments += @('--requests', 1)
    }
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500

    if ($Bench) {
        $env:NAVAK_BENCH_PANES = $Panes
        $out = Join-Path $work 'bench.out'
        $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out `
            -ArgumentList @('--no-focus', '--no-engine-start', '--theme=dark', '--bench-feed')
        $peak = 0
        $deadline = (Get-Date).AddSeconds([Math]::Max($Seconds, 900))
        while (-not $app.HasExited) {
            if ((Get-Date) -gt $deadline) { Stop-Process -Id $app.Id -Confirm:$false; break }
            try {
                $private = (Get-Process -Id $app.Id -ErrorAction Stop).PrivateMemorySize64
                if ($private -gt $peak) { $peak = $private }
            } catch { }
            Start-Sleep -Milliseconds 100
        }
        $lines = @(Get-Content $out -Encoding UTF8)
        $lines | Where-Object { $_ -match '^(BENCH|RESULT|MEMORY)' }
        "PEAK private_mb={0:N1}" -f ($peak / 1MB)
        $stream = $lines | Where-Object { $_ -like 'RESULT stream_work*' } | Select-Object -Last 1
        if (-not $stream) { throw 'the measurement printed no stream_work line' }
        "CHECK ok bench"
        return
    }

    if ($Shot) {
        New-Item -ItemType Directory -Force $Shot | Out-Null
        $steps = @(
            'pick:Запросы: вопрос', 'until:cards=ask-branch',
            'beside:Запросы: разрешения', 'until:cards=ask-branch|perm-bash',
            'wait:30', 'dump', 'wait:240',
            'beside-next', 'beside-next', 'until:panes=4', 'focus:1', 'wait:60', 'dump', 'wait:240',
            'quit'
        )
        foreach ($theme in @('dark', 'light')) {
            Get-ChildItem -Path $env:NAVAK_HOME -Recurse -Filter 'split.json' -ErrorAction SilentlyContinue | Remove-Item -Force
            $shots = @((Join-Path $Shot "split-2-$theme.png"), (Join-Path $Shot "split-4-$theme.png"))
            Invoke-Window -Steps $steps -Theme $theme -Shots $shots
        }
        "CHECK ok shots=$Shot"
        return
    }

    $first = @(
        # An `expect` holds for the state line of the step after it.
        'pick:Запросы: вопрос', 'until:cards=ask-branch', 'expect:panes=1', 'dump',
        'beside:Запросы: разрешения', 'until:cards=ask-branch|perm-bash',
        'expect:panes=2', 'expect:focus=2', 'expect:background=1', 'dump',
        'beside-next', 'beside-next', 'until:panes=4',
        'expect:focus=4', 'expect:background=3', 'dump',
        # Pane 1 in front; "allow" pressed on pane 2's card must not leave.
        'expect:focus=1', 'focus:1', 'sleep:600',
        'expect:held_back=1', 'force:2',
        'sleep:300', 'expect:answered=0|0|0|0', 'expect:cards=ask-branch|perm-bash|-|-', 'dump',
        # Pane 2 in front: its card answers with its own key.
        'expect:focus=2', 'focus:2', 'sleep:600', 'key:f7', 'sleep:600', 'key:enter',
        'until:answered=0|1|0|0', 'expect:held_back=1', 'dump',
        # The palette picks a pane; Ctrl+W closes it.
        'palette:split::FocusPane3', 'until:focus=3',
        'key:ctrl-w', 'until:panes=3', 'expect:focus=2', 'dump',
        'expect:left=0.30', 'drag:0.3',
        'dump', 'quit'
    )
    Invoke-Window -Steps $first
    $before = $lastLines | Where-Object { $_ -like 'SPLIT step=quit*' } | Select-Object -Last 1
    $shown = Get-Field $before 'sessions'
    if (-not $shown) { throw 'the first run printed no sessions' }
    $answers = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'ANSWER *' })
    $answers
    if ($answers.Count -ne 1 -or $answers[0] -notmatch 'request=perm-bash') {
        throw "the engine got $($answers.Count) answer(s); exactly one, to perm-bash, was expected"
    }
    $layout = @(Get-ChildItem -Path $env:NAVAK_HOME -Recurse -Filter 'split.json' -ErrorAction SilentlyContinue)
    if ($layout.Count -lt 1) { throw "the window kept no layout under $($env:NAVAK_HOME)" }

    # A new window in the same home: the layout comes back.
    $second = @(
        'until:panes=3', "expect:sessions=$shown", 'expect:left=0.30', 'dump',
        'leave', 'until:panes=1', 'expect:background=0', 'dump',
        'quit'
    )
    Invoke-Window -Steps $second
    "CHECK ok answers=1 held_back=1 restored=$shown"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_BENCH_PANES -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
