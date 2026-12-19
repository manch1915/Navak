# Opens a session against a stand-in engine with task lists and suggestions
# and runs the task strip and the next-step button from the keyboard: the
# strip says 3/7 with the running task, Ctrl+T opens the list, arrows move,
# Enter goes to the task's card in the feed, Esc closes and gives focus back;
# a message sent gets a turn that finishes the list (the strip goes) and a
# suggestion: Tab in the empty field puts it there without sending, Enter
# sends; after the second message only a late suggestion for the turn before
# comes and nothing is offered; Tab in a field with text leaves it alone,
# Right in the empty field takes it; the button puts it in the field. Fails
# (throws) when an expectation is missed or the engine took another number
# of messages. Optionally photographs the window.
#
#   pwsh -File scripts\tasks-check.ps1 [-Pick Ревью] [-Steps <steps>] [-Theme dark|light]
#       [-Shot out.png -Stage strip|suggestion] [-Tasks 7] [-TargetDir C:\Projects\navak\target] [-Profile release]
#
# Starts `examples/fake_engine.exe --tasks <Tasks>` (every transcript ends
# with a list in progress; each message gets a turn and `SUGGEST` lines,
# counts only), opens the window with `--act=pick:<Pick>` and
# `--tasks-act=<Steps>`, no focus, no engine start; prints the window's TASKS
# and ACT lines and the engine's SEND and SUGGEST lines; stops both. -Shot
# photographs the strip open (-Stage strip) or the button under the answer
# (-Stage suggestion) and leaves `quit` out. -Tasks 50 gives a long list.
param(
    [string]$Pick = 'Ревью',
    [string]$Steps = '',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [ValidateSet('strip', 'suggestion')][string]$Stage = 'strip',
    [int]$Tasks = 7,
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$Seconds = 240
)

# The stand-in's transcript has 60 rows before the list; the list's card is
# row 61. Its list: 3 of 7 done, the 4th (cursor 3) running.
$taskSteps = @(
    'wait:20', 'expect:strip=3/7', 'expect:shows=true', 'expect:incomplete=false',
    'expect:suggestion=false', 'expect:button=false', 'dump',
    'key:ctrl-t', 'expect:open=true', 'expect:focus=tasks', 'expect:cursor=3', 'dump',
    'key:down', 'expect:cursor=4', 'dump',
    'key:up', 'key:up', 'expect:cursor=2', 'dump',
    'key:enter', 'expect:open=false', 'expect:focus=feed', 'expect:feed_cursor=61', 'dump',
    'key:ctrl-t', 'expect:open=true', 'dump',
    'key:escape', 'expect:open=false', 'expect:focus=feed', 'dump'
)
$suggestSteps = @(
    'focus', 'type:поехали', 'key:enter', 'wait:60',
    'expect:sent=1', 'expect:field_chars=0', 'expect:shows=false',
    'expect:suggestion=true', 'expect:button=true', 'expect:suggestion_chars=27', 'dump'
)
$afterSuggest = @(
    # Tab in the empty field: the suggestion goes in, nothing is sent.
    'key:tab', 'expect:field_chars=27', 'expect:suggestion=false', 'expect:button=false', 'expect:sent=1', 'dump',
    'key:enter', 'wait:60', 'expect:sent=2', 'expect:field_chars=0', 'dump',
    # The second turn has only a late suggestion for the first: nothing offered.
    'wait:30', 'expect:suggestion=false', 'expect:button=false', 'dump',
    'type:ещё', 'key:enter', 'wait:60', 'expect:sent=3', 'expect:suggestion=true', 'dump',
    # Tab with text in the field leaves the suggestion alone; Right in the empty field takes it.
    'type:а', 'key:tab', 'expect:suggestion=true', 'expect:field_chars=1', 'dump',
    'focus', 'clear', 'key:right', 'expect:field_chars=27', 'expect:suggestion=false', 'expect:sent=3', 'dump',
    'clear', 'type:дальше', 'key:enter', 'wait:60', 'expect:sent=4', 'expect:button=true', 'dump',
    'click:next', 'expect:field_chars=27', 'expect:sent=4', 'expect:focus=field', 'expect:button=false', 'dump',
    'quit'
)
$expectSends = 4
if (-not $Steps) {
    if ($Shot -and $Stage -eq 'strip') { $Steps = (@('wait:20', 'key:ctrl-t', 'dump') -join ','); $expectSends = 0 }
    elseif ($Shot) { $Steps = ($suggestSteps -join ','); $expectSends = 1 }
    else { $Steps = (($taskSteps + $suggestSteps + $afterSuggest) -join ',') }
} else {
    $expectSends = -1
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

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-tasks-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-tasks-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--tasks', $Tasks)
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--tasks-act=$Steps`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'TASKS done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'TASKS*' -or $_ -like 'ACT*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'SEND*' -or $_ -like 'SUGGEST*' })
    $engineLines
    $failedLine = $lines | Where-Object { $_ -like 'TASKS failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no TASKS failed= line' }
    $failed = [int]($failedLine -replace '^TASKS failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    $sends = @($engineLines | Where-Object { $_ -like 'SEND n=*' }).Count
    # A suggestion is never sent by itself: every message is one the steps sent.
    if ($expectSends -ge 0 -and $sends -ne $expectSends) { throw "the engine took $sends message(s), expected $expectSends" }
    $suggested = @($engineLines | Where-Object { $_ -like 'SUGGEST*' }).Count
    "CHECK ok sends=$sends suggestions=$suggested"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
