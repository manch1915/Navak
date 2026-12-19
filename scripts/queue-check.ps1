# Opens a session against a stand-in engine with a message queue and runs the
# queue end to end from the keyboard: three messages queued during a turn,
# one edited, one removed, two reordered, one steered into the turn, the last
# one taken back into the field and sent again, the turn stopped with Esc,
# the paused queue continued, and Enter switched to steer. Fails (throws)
# when an expectation of the steps is missed or the engine saw other
# operations than the steps make. Optionally photographs the window.
#
#   pwsh -File scripts\queue-check.ps1 [-Pick Ревью] [-Steps <steps>] [-Theme dark|light] [-Shot out.png]
#       [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#
# Starts `examples/fake_engine.exe --queue 1` (every session idle; a message
# starts a turn that runs until it is stopped; `QUEUE op=` lines name ids and
# counts, never the text), opens the window with `--act=pick:<Pick>` and
# `--queue-act=<Steps>`, no focus, no engine start; prints the window's QUEUE
# and ACT lines and the engine's QUEUE and SEND lines; stops both. For a
# picture of the cards, pass steps that end without `quit` (the default
# steps with -Shot stop before the turn is stopped, with cards on screen).
param(
    [string]$Pick = 'Ревью',
    [string]$Steps = '',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$Seconds = 240
)

# Message ids are the stand-in engine's, given in send order: 1 первое,
# 2 второе, 3 третье, 4 четвёртое, 5 второе again (taken back and resent),
# 6 шестое. Stages in `order` (ids joined by /): a after the turn, s to steer, S steered.
$queueSteps = @(
    'focus',
    'type:первое', 'key:enter', 'until:sent=1', 'until:turn=true', 'expect:cards=0', 'dump',
    'type:второе', 'key:enter', 'until:sent=2', 'until:cards=1',
    'type:третье', 'key:enter', 'until:sent=3', 'until:cards=2',
    'type:четвёртое', 'key:enter', 'until:sent=4', 'until:cards=3',
    'expect:order=2a/3a/4a', 'expect:enter_mode=queue', 'dump',
    # Onto the cards; Enter edits the last one, Enter in the edit saves it.
    'key:ctrl-up', 'expect:selected=4', 'until:focus=cards',
    'key:enter', 'expect:editing=4', 'until:focus=edit',
    'type:!', 'key:enter', 'expect:editing=-', 'until:selected_chars=10', 'until:focus=cards', 'dump',
    # Remove it; the neighbour takes the selection. Move it up, steer it.
    'key:delete', 'expect:selected=3', 'until:order=2a/3a',
    'key:alt-up', 'until:order=3a/2a',
    'key:ctrl-enter', 'until:order=3S/2a', 'dump',
    # Back to the field; Up in the empty field takes the last waiting one back.
    'key:escape', 'until:focus=field',
    'key:up', 'expect:chars=6', 'until:order=3S', 'dump',
    'key:enter', 'until:sent=5', 'until:order=3S/5a',
    # Esc in the field stops the turn; the queue pauses with its strip.
    'key:escape', 'until:turn=false', 'until:paused=true', 'expect:order=5a', 'expect:pause_strip=true', 'dump'
)
$afterStop = @(
    'key:ctrl-shift-enter', 'until:paused=false', 'until:turn=true', 'until:cards=0', 'dump',
    'key:alt-enter', 'until:enter_mode=steer',
    'type:шестое', 'key:enter', 'until:sent=6', 'until:order=6S', 'dump',
    'key:alt-enter', 'until:enter_mode=queue', 'quit'
)
if (-not $Steps) {
    if ($Shot) { $Steps = ($queueSteps -join ',') }
    else { $Steps = (($queueSteps + $afterStop) -join ',') }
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

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-queue-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-queue-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--queue', 1)
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--queue-act=$Steps`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'QUEUE done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'QUEUE*' -or $_ -like 'ACT*' -or $_ -like 'MEMORY*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'QUEUE*' -or $_ -like 'SEND*' })
    $engineLines
    $failedLine = $lines | Where-Object { $_ -like 'QUEUE failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no QUEUE failed= line' }
    $failed = [int]($failedLine -replace '^QUEUE failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if (-not $Shot) {
        # What the engine must have seen, once each: no operation lost, none doubled.
        $expected = [ordered]@{
            'SEND n='                                           = 6
            'QUEUE op=edit item=4 status=Queued'                = 1
            'QUEUE op=cancel item=4 '                           = 1
            'QUEUE op=move item=3 status=Queued'                = 1
            'QUEUE op=steer item=3 status=Sending'              = 1
            'QUEUE op=cancel item=2 '                           = 1
            'QUEUE op=interrupt session=* stopped=2 paused=true' = 1
            'QUEUE op=resume '                                  = 1
            'QUEUE op=deliver item=5 '                          = 1
            'QUEUE op=send item=6 delivery=Steer turn=true'     = 1
        }
        foreach ($pattern in $expected.Keys) {
            $count = @($engineLines | Where-Object { $_ -like "$pattern*" }).Count
            if ($count -ne $expected[$pattern]) { throw "the engine saw '$pattern' $count time(s), expected $($expected[$pattern])" }
        }
        $refused = @($engineLines | Where-Object { $_ -like '*refused=*' }).Count
        if ($refused -gt 0) { throw "the engine refused $refused queue operation(s)" }
        "CHECK ok sends=6 operations=$($expected.Count - 1)"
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
