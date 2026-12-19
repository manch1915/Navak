# Opens a session whose made-up agent asks for permissions and questions,
# runs steps on the request card and checks what reached the stand-in engine.
# Optionally photographs the window. Fails (throws) when an expectation of
# the steps is missed, or the engine got other answers or messages than the
# scenario allows.
#
#   pwsh -File scripts\requests-check.ps1 [-Steps <steps>] [-Theme dark|light] [-Shot out.png]
#
# Starts `examples/fake_engine.exe --requests 1` (two sessions: «Запросы:
# разрешения» with a command and an edit, then a question, a request the
# agent withdraws and a web fetch; «Запросы: вопрос» with a question that
# wants free text; it prints an `ANSWER` line per answer and a `SEND` line
# per message), opens the window with `--act=pick:Запросы: разрешения` and
# `--requests-act=<Steps>`, no focus, no engine start; prints the window's
# REQUESTS lines and the engine's ANSWER, SEND, OPENED and WITHDRAWN lines;
# stops both.
#
# The default steps go end to end: switching sessions keeps the request and
# arms its card again; Enter in the message field sends the message and
# leaves the request open; digits and letters typed in the field once the
# card is ready answer nothing; focus coming into the card holds it back
# again; a held key does not answer; one press of "always" only marks it; "for this session"
# with the keyboard alone; the next request ignores a press that comes with
# it; a refusal with a reason (Enter in the reason field); questions with a
# single and a multiple choice; a request the agent withdraws while its card
# is open, and a late answer to it that never goes out, not even to the
# next request; "allow" as a click; the other session's question answered
# with free Cyrillic text. For a picture, leave `quit` out of the steps.
#
# `-Scenario big-input` runs the stand-in engine with `--big-input 1`
# instead: a file write of about 200 KiB announced without its input. Its
# card loads the input (`requests.input`) and offers refusing only until
# then; switching away mid-load gives that read up, and its late answer
# lands nowhere; once the input is there the card shows every line and
# holds presses back again before "allow" goes. The next request's input
# is over what the engine hands out (`too_large`): refusing only. The
# engine's INPUT lines must show two reads of the write and the refusal.
param(
    [string]$Steps = '',
    [ValidateSet('default', 'big-input')]
    [string]$Scenario = 'default',
    [int]$Sessions = 40,
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [int]$Seconds = 240
)

$defaultSteps = @(
    # Two requests in the first session, one in the second.
    'expect:shown=perm-bash', 'expect:position=1/2', 'expect:total=3', 'expect:waiting=2', 'dump',
    # Away and back: the request is still there, and armed again from zero.
    'pick:Запросы: вопрос', 'expect:shown=ask-branch', 'dump',
    'pick:Запросы: разрешения', 'expect:shown=perm-bash', 'expect:armed=false', 'dump',
    # Enter in the field: a message, never an answer.
    'focus:field', 'type:проверка поля', 'key:enter', 'wait:20',
    'expect:shown=perm-bash', 'expect:state=open', 'expect:answered=0', 'dump',
    # The card is ready, focus in the field: digits and letters there are
    # text, never answers, "always" and "remember" included.
    'sleep:600', 'expect:armed=true', 'dump',
    'key:1', 'key:2', 'key:3', 'key:y', 'key:a', 'key:shift-r', 'key:r', 'key:d', 'wait:10',
    'expect:shown=perm-bash', 'expect:state=open', 'expect:answered=0', 'expect:focus=field', 'expect:confirm=-', 'dump',
    # Into the card: focus coming in holds it back again, then it is ready.
    'key:f7', 'expect:focus=card', 'expect:armed=false', 'dump',
    'sleep:600', 'expect:armed=true', 'dump',
    # A held key does not answer.
    'held:enter', 'expect:state=open', 'expect:answered=0', 'expect:turned_away=1', 'dump',
    # "Always" from the keyboard takes a second press: one only marks it,
    # and the mark runs out.
    'key:a', 'expect:confirm=AllowAlways', 'expect:answered=0', 'expect:state=open', 'dump',
    'sleep:3200', 'expect:confirm=-', 'expect:answered=0', 'dump',
    # For this session, keyboard only; the edit is next and keeps the focus.
    # A press that comes right after, with the new card, is turned away.
    'key:s', 'key:y', 'expect:shown=perm-edit', 'expect:position=1/1', 'expect:state=open',
    'expect:answered=1', 'expect:turned_away=2', 'expect:focus=card', 'dump',
    # Refuse with a reason: M to the field, Enter there refuses.
    'sleep:600', 'key:m', 'expect:focus=reason', 'dump',
    'reason:Не трогай этот файл\, сделай копию', 'key:enter', 'wait:20', 'expect:answered=2', 'dump',
    # The agent asks questions next.
    'expect:kind=Question', 'expect:questions=2', 'until:shown=ask-db',
    'key:f7', 'sleep:600', 'choose:0:1', 'choose:1:0', 'choose:1:1', 'submit', 'wait:20', 'expect:answered=3', 'dump',
    # The agent withdraws its next request while the card shows it.
    'until:shown=perm-curl', 'remember',
    'expect:shown=-', 'until:notice=WithdrawnByAgent',
    'stale:allow', 'expect:turned_away=3', 'expect:answered=3', 'dump',
    # The next one: the late answer still does not land on it.
    'expect:notice=-', 'until:shown=perm-fetch',
    'stale:allow', 'expect:state=open', 'expect:turned_away=4', 'dump',
    'sleep:600', 'click:allow', 'wait:20', 'expect:answered=4', 'expect:shown=-', 'expect:total=1', 'expect:waiting=1', 'dump',
    # The other session: free text in Cyrillic.
    'pick:Запросы: вопрос', 'wait:10', 'expect:shown=ask-branch', 'expect:questions=1', 'dump',
    'sleep:600', 'other:0:feat/запросы-окна', 'submit', 'wait:20',
    'expect:answered=5', 'expect:total=0', 'expect:waiting=0', 'dump', 'quit'
) -join ','
$bigSteps = @(
    # Loading: refusing only, so "allow" does nothing at all.
    'expect:shown=perm-write', 'expect:kind=Permission', 'expect:allow=false', 'dump',
    'click:allow', 'expect:answered=0', 'expect:turned_away=0',
    # Away mid-load and back after the first read answered: it landed
    # nowhere, and the card reads the input anew.
    'pick:Запросы: вопрос', 'expect:shown=ask-branch', 'sleep:1600',
    'pick:Запросы: разрешения', 'expect:shown=perm-write', 'expect:input=loading', 'expect:allow=false', 'dump',
    # The input arrives whole: allowing is offered, and the card holds the
    # first press back, since what it shows just changed.
    'until:input=loaded', 'click:allow', 'expect:answered=0', 'expect:turned_away=1',
    'expect:allow=true', 'expect:lines=4001', 'dump',
    'sleep:600', 'click:allow', 'wait:20', 'expect:answered=1', 'dump',
    # Over what the engine hands out: refusing only, with the reason.
    'until:shown=perm-huge', 'until:input=failed:TooLarge', 'expect:allow=false', 'dump',
    'sleep:600', 'click:allow', 'expect:answered=1',
    'click:deny', 'wait:20', 'expect:answered=2', 'expect:shown=-', 'dump', 'quit'
) -join ','
if (-not $Steps) { $Steps = if ($Scenario -eq 'big-input') { $bigSteps } else { $defaultSteps } }

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
# NAVAK_BIN_DIR points at a folder holding navak-app.exe and examples\fake_engine.exe
# when the build output is not under this checkout (a shared target directory).
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
$exe = Join-Path $binDir 'navak-app.exe'
$fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-requests-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-requests-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--requests', 1)
    if ($Scenario -eq 'big-input') { $fakeArguments += @('--big-input', 1) }
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", '"--act=pick:Запросы: разрешения"', "`"--requests-act=$Steps`"")
    # Hidden: a debug build is a console program, and its console window
    # would otherwise open on the desktop.
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'REQUESTS done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'REQUESTS*' -or $_ -like 'ACT*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object {
            $_ -like 'ANSWER*' -or $_ -like 'SEND*' -or $_ -like 'OPENED*' -or $_ -like 'WITHDRAWN*' -or $_ -like 'INPUT*' })
    $engineLines
    $failedLine = $lines | Where-Object { $_ -like 'REQUESTS failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no REQUESTS failed= line' }
    $failed = [int]($failedLine -replace '^REQUESTS failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if ($Steps -eq $bigSteps) {
        $answers = @($engineLines | Where-Object { $_ -like 'ANSWER n=*' })
        $want = @(
            @{ Request = 'perm-write'; Decision = 'AllowOnce' },
            @{ Request = 'perm-huge'; Decision = 'Deny' }
        )
        if ($answers.Count -ne $want.Count) { throw "the engine took $($answers.Count) answer(s), expected $($want.Count)" }
        for ($i = 0; $i -lt $want.Count; $i++) {
            $line = $answers[$i]
            $w = $want[$i]
            if ($line -notmatch "request=$($w.Request) " -or $line -notmatch "decision=$($w.Decision) ") {
                throw "answer $($i + 1) is not $($w.Request) $($w.Decision): $line"
            }
        }
        if ($engineLines | Where-Object { $_ -like 'ANSWER refused*' }) { throw 'an answer reached the engine for a closed request' }
        $reads = @($engineLines | Where-Object { $_ -like 'INPUT request=perm-write *' }).Count
        if ($reads -ne 2) { throw "the write's input was read $reads time(s), expected 2 (one given up, one taken)" }
        $refusals = @($engineLines | Where-Object { $_ -like 'INPUT refused*' })
        if ($refusals.Count -ne 1 -or $refusals[0] -notlike '*request=perm-huge reason=too_large*') {
            throw "expected one too_large refusal for perm-huge: $($refusals -join '; ')"
        }
        "CHECK ok big-input answers=$($answers.Count) reads=$reads refused=$($refusals.Count)"
    } elseif ($Steps -eq $defaultSteps) {
        $answers = @($engineLines | Where-Object { $_ -like 'ANSWER n=*' })
        $want = @(
            @{ Request = 'perm-bash'; Decision = 'AllowSession'; Expected = '-' },
            @{ Request = 'perm-edit'; Decision = 'Deny'; Expected = 'true' },
            @{ Request = 'ask-db'; Decision = 'AllowOnce'; Expected = 'true' },
            @{ Request = 'perm-fetch'; Decision = 'AllowOnce'; Expected = '-' },
            @{ Request = 'ask-branch'; Decision = 'AllowOnce'; Expected = 'true' }
        )
        if ($answers.Count -ne $want.Count) { throw "the engine took $($answers.Count) answer(s), expected $($want.Count)" }
        for ($i = 0; $i -lt $want.Count; $i++) {
            $line = $answers[$i]
            $w = $want[$i]
            if ($line -notmatch "request=$($w.Request) " -or $line -notmatch "decision=$($w.Decision) " -or $line -notmatch "expected=$($w.Expected)$") {
                throw "answer $($i + 1) is not $($w.Request) $($w.Decision) expected=$($w.Expected): $line"
            }
        }
        if ($engineLines | Where-Object { $_ -like 'ANSWER refused*' }) { throw 'an answer reached the engine for a closed request' }
        if ($engineLines | Where-Object { $_ -like 'ANSWER*request=perm-curl*' }) { throw 'the withdrawn request was answered' }
        $sends = @($engineLines | Where-Object { $_ -like 'SEND n=*' }).Count
        if ($sends -ne 1) { throw "the engine took $sends message(s), expected the one typed in the field" }
        "CHECK ok answers=$($answers.Count) sends=$sends"
    } else {
        "CHECK ok steps-only"
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
