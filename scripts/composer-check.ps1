# Opens a session against a stand-in engine, runs steps on the message field
# and checks what they did; with -Bench measures typing and a 1 MiB paste
# instead. Optionally photographs the window. Fails (throws) when an
# expectation of the steps is missed or the engine got another number of
# messages than expected.
#
#   powershell -File scripts\composer-check.ps1 -Pick Ревью [-SendFail] [-Steps <steps> -ExpectSends <n>] [-Theme dark|light] [-Shot out.png]
#   powershell -File scripts\composer-check.ps1 -Pick Ревью -Bench
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -Menus      # the / and @ menus
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -LoseAnswer # a lost answer repeats once
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -OldEngine  # an engine before 1.12
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -Attach     # attachments and their refusals
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -Draft      # a draft outlives a restart
#   pwsh -File scripts\composer-check.ps1 -Pick Ревью -History    # Up and Down through sent messages
#
# -Attach: a file from disk goes by path, a missing one is refused, a pasted
# screen picture (BMP, 3000x2000) is made smaller and goes as bytes, a 2 MiB
# paste becomes an attachment instead of text and the stand-in refuses it
# (`--attach-limit`), Ctrl+Shift+Backspace takes attachments off, and the
# message carries the two that are ready. -Draft runs the window twice with
# one NAVAK_HOME: a draft typed in the first run is back in the second.
# -History sends two messages and walks them with Up and Down.
#
# -Menus writes a small folder (a .gitignore'd node_modules, Cyrillic names,
# a name with spaces) and gives it to every project (`--files-root`), lists
# 3,000 extra skills (`--commands`), and walks both menus by their keys:
# Esc closes only the menu, Enter and Tab pick, arrows wrap, focus leaving
# the field closes the menu, the picked item becomes a chip and Enter then
# sends. -LoseAnswer makes the stand-in engine
# take the first message and drop the connection before answering: the
# field must repeat it under the same id by itself, the engine must see the
# repeat and queue it once (`SEND repeat`). -OldEngine refuses ids like an
# engine before 1.12: the field must fall back and still send.
#
# Starts `examples/fake_engine.exe` (which takes `sessions.send`, prints a
# `SEND n=` line per message taken and echoes it into the feed; -SendFail
# refuses every message and prints `SEND refused`), opens the window with
# `--act=pick:<Pick>` and `--composer-act=<Steps>` (or `--bench-composer`), no
# focus, no engine start; prints the window's COMPOSER, BENCH, MEMORY and ACT
# lines and the engine's SEND lines; stops both.
#
# The default steps go end to end and state what each must show
# (`expect:<key>=<value>` before the step whose state line it checks): two
# lines typed with Shift+Enter between, Enter sends and the field empties
# while the feed grows; Ctrl+A and Ctrl+C in the field over a seeded
# clipboard, the feed's own selection staying empty; Esc in an empty field
# hands focus to the feed and F6 brings it back; with the link down Enter
# keeps the text; Ctrl+Enter during a turn steers. With -SendFail the field
# keeps the text and says it was not sent. For a picture, leave `quit` out
# of the steps.
param(
    [Parameter(Mandatory)][string]$Pick,
    [string]$Steps = '',
    [int]$ExpectSends = -1,
    [switch]$Bench,
    [switch]$SendFail,
    [switch]$Menus,
    [switch]$LoseAnswer,
    [switch]$OldEngine,
    [switch]$Attach,
    [switch]$Draft,
    [switch]$History,
    [int]$Sessions = 40,
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [int]$Seconds = 240,
    [string]$FakeArgs = ''
)

$sendSteps = @(
    'focus', 'type:Привет 👋🏽 мир', 'key:shift-enter', 'type:вторая строка @src/main.rs',
    'expect:lines=2', 'expect:can_send=true', 'dump',
    'key:enter', 'wait:30', 'expect:chars=0', 'expect:sent=1', 'expect:feed_rows=61', 'expect:notice=-', 'expect:can_send=false', 'dump',
    'type:выделю всё', 'clipboard:seed', 'expect:selection=0-19', 'key:ctrl-a',
    'expect:clipboard_chars=10', 'expect:feed_selection=false', 'key:ctrl-c',
    'clear', 'state:idle', 'key:escape', 'expect:focus=feed', 'dump', 'expect:focus=field', 'key:f6',
    'link:down', 'type:без связи', 'expect:chars=9', 'expect:sent=1', 'expect:can_send=false', 'key:enter',
    'link:up', 'state:turn', 'key:ctrl-enter', 'wait:30', 'expect:sent=2', 'expect:chars=0', 'expect:feed_rows=62', 'dump', 'quit'
) -join ','
$failSteps = @(
    'focus', 'type:не уйдёт', 'key:enter', 'wait:30',
    'expect:chars=8', 'expect:sent=0', 'expect:sending=false', 'expect:notice=Refused(Unavailable)', 'dump',
    'clear', 'expect:notice=-', 'dump', 'quit'
) -join ','
$menuSteps = @(
    'focus', 'type:/', 'wait:30', 'expect:menu=command', 'expect:menu_status=Ready', 'expect:menu_pick=ёлка-проверка', 'dump',
    'type:елк', 'wait:20', 'expect:menu_items=1', 'expect:menu_pick=ёлка-проверка', 'dump',
    'key:escape', 'expect:menu=-', 'expect:focus=field', 'expect:chars=4', 'expect:sent=0', 'dump',
    'type:а', 'expect:menu=-', 'dump',
    'clear', 'type:/rev', 'wait:20', 'expect:menu_pick=review', 'dump',
    'key:enter', 'wait:10', 'expect:menu=-', 'expect:chips=1', 'expect:chip_kinds=command', 'expect:chars=8', 'expect:sent=0', 'dump',
    'clear', 'type:/', 'wait:30', 'key:down', 'expect:menu_pick=deploy', 'dump',
    'key:up', 'expect:menu_pick=ёлка-проверка', 'dump',
    'key:up', 'expect:menu_pick=review', 'dump',
    'key:pageup', 'key:pagedown', 'expect:menu=command', 'dump',
    'key:tab', 'expect:menu=-', 'expect:chip_kinds=command', 'dump',
    'clear', 'type:@', 'wait:60', 'expect:menu=mention', 'expect:menu_status=Ready', 'dump',
    'key:shift-f6', 'expect:menu=-', 'dump', 'key:f6', 'expect:focus=field', 'dump',
    'type:отчет', 'wait:20', 'expect:menu_items=1', 'expect:menu_pick=docs/Отчёт_за_ноябрь.md', 'dump',
    'key:tab', 'expect:menu=-', 'expect:chips=1', 'expect:chip_kinds=path', 'dump',
    'type:глянь', 'key:enter', 'wait:30', 'expect:sent=1', 'expect:chars=0', 'dump',
    'type:@node', 'wait:20', 'expect:menu=mention', 'expect:menu_items=0', 'dump',
    'key:escape', 'expect:menu=-', 'expect:focus=field', 'dump', 'quit'
) -join ','
$loseSteps = @(
    'focus', 'type:дойдёт один раз', 'key:enter', 'wait:240',
    'expect:sent=1', 'expect:chars=0', 'expect:sending=false', 'expect:notice=-', 'dump', 'quit'
) -join ','
$historySteps = @(
    'focus', 'type:один', 'key:enter', 'wait:30', 'type:второе сообщение', 'key:enter', 'wait:30', 'expect:chars=0', 'expect:sent=2', 'dump',
    'key:up', 'expect:chars=16', 'dump', 'key:up', 'expect:chars=4', 'dump',
    'key:down', 'expect:chars=16', 'dump', 'key:down', 'expect:chars=0', 'dump',
    'type:своё слово', 'key:up', 'expect:chars=10', 'dump', 'quit'
) -join ','
$draftFirst = @(
    'focus', 'type:черновик переживёт перезапуск', 'expect:chars=29', 'dump',
    'wait:150', 'expect:draft_saves=1', 'dump', 'quit'
) -join ','
$draftSecond = @('wait:90', 'expect:chars=29', 'dump', 'quit') -join ','
# -Attach builds its steps once its files exist.
if (-not $Steps -and -not $Attach) {
    if ($Draft) { $Steps = $draftSecond; if ($ExpectSends -lt 0) { $ExpectSends = 0 } }
    elseif ($History) { $Steps = $historySteps; if ($ExpectSends -lt 0) { $ExpectSends = 2 } }
    elseif ($SendFail) { $Steps = $failSteps; if ($ExpectSends -lt 0) { $ExpectSends = 0 } }
    elseif ($Menus) { $Steps = $menuSteps; if ($ExpectSends -lt 0) { $ExpectSends = 1 } }
    elseif ($LoseAnswer) { $Steps = $loseSteps; if ($ExpectSends -lt 0) { $ExpectSends = 1 } }
    else { $Steps = $sendSteps; if ($ExpectSends -lt 0) { $ExpectSends = 2 } }
}


$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\$Profile\navak-app.exe"
$fakeExe = Join-Path $root "target\$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-composer-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-composer-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4)
    if ($SendFail) { $fakeArguments += @('--send-fail', 1) }
    if ($LoseAnswer) { $fakeArguments += @('--lose-answers', 1) }
    if ($OldEngine) { $fakeArguments += @('--old-engine', 1) }
    if ($Menus) {
        # A folder for the @ menu: what .gitignore hides must not be offered.
        $files = Join-Path $work 'files'
        foreach ($rel in @('src\main.rs', 'src\composer\menu.rs', 'docs\Отчёт за ноябрь.md', 'docs\ёлка.txt', 'node_modules\left-pad\index.js')) {
            $full = Join-Path $files $rel
            New-Item -ItemType Directory -Force (Split-Path -Parent $full) | Out-Null
            Set-Content -LiteralPath $full -Value 'x' -Encoding UTF8
        }
        Set-Content -LiteralPath (Join-Path $files '.gitignore') -Value 'node_modules/' -Encoding UTF8
        $fakeArguments += @('--files-root', "`"$files`"", '--commands', 3000)
    }
    if ($Attach) {
        $files = Join-Path $work 'files'
        New-Item -ItemType Directory -Force $files | Out-Null
        $note = Join-Path $files 'заметка.txt'
        Set-Content -LiteralPath $note -Value 'вложение' -Encoding UTF8
        $missing = Join-Path $files 'нет такого.txt'
        $fakeArguments += @('--attach-limit', 1048576)
        if (-not $Steps) {
            $Steps = @(
                'focus', "attach:$note", 'wait:40', 'expect:attach_ready=1', 'dump',
                "attach:$missing", 'wait:20', 'expect:attach_refused=1', 'dump',
                'key:ctrl-shift-backspace', 'expect:attachments=1', 'dump',
                'paste-image:3000x2000', 'wait:180', 'expect:attach_ready=2', 'dump',
                'paste-text:2097152', 'wait:90', 'expect:chars=0', 'expect:attach_refused=1', 'dump',
                'key:ctrl-shift-backspace', 'expect:attachments=2', 'dump',
                'type:вот файлы', 'key:enter', 'wait:30', 'expect:sent=1', 'expect:attachments=0', 'dump', 'quit'
            ) -join ','
            if ($ExpectSends -lt 0) { $ExpectSends = 1 }
        }
    }
    $fakeArguments += ($FakeArgs -split ' ' | Where-Object { $_ })
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    function Invoke-Window([string]$chain, [string]$name) {
        $out = Join-Path $work $name
        $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"")
        if ($Bench) {
            $arguments += '--bench-composer'
            $marker = 'BENCH done'
        } else {
            $arguments += "`"--composer-act=$chain`""
            $marker = 'COMPOSER done'
        }
        $script:app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
        $deadline = (Get-Date).AddSeconds($Seconds)
        while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern $marker -Quiet))) {
            if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
            if ($script:app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($script:app.ExitCode)" }
            Start-Sleep -Milliseconds 200
        }
        return $out
    }
    if ($Draft) {
        # The first window types a draft and closes; the second must find it.
        $first = Invoke-Window $draftFirst 'app-first.out'
        Start-Sleep -Milliseconds 800
        if (-not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false; Start-Sleep -Milliseconds 500 }
        $firstLines = Get-Content $first -Encoding UTF8
        $firstLines | Where-Object { $_ -like 'COMPOSER*' }
        $firstFailed = $firstLines | Where-Object { $_ -like 'COMPOSER failed=*' } | Select-Object -Last 1
        if ($firstFailed -ne 'COMPOSER failed=0') { throw "the first window missed: $firstFailed" }
    }
    $out = Invoke-Window $Steps 'app.out'
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'COMPOSER*' -or $_ -like 'BENCH*' -or $_ -like 'MEMORY*' -or $_ -like 'ACT*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'SEND*' -or $_ -like 'PUT*' })
    $engineLines
    if (-not $Bench) {
        $sends = @($engineLines | Where-Object { $_ -like 'SEND n=*' }).Count
        $refused = @($engineLines | Where-Object { $_ -like 'SEND refused*' }).Count
        $repeats = @($engineLines | Where-Object { $_ -like 'SEND repeat*' }).Count
        $lost = @($engineLines | Where-Object { $_ -like 'SEND lost-answer*' }).Count
        $unsupported = @($engineLines | Where-Object { $_ -like 'SEND unsupported*' }).Count
        $failedLine = $lines | Where-Object { $_ -like 'COMPOSER failed=*' } | Select-Object -Last 1
        if (-not $failedLine) { throw 'the check printed no COMPOSER failed= line' }
        $failed = [int]($failedLine -replace '^COMPOSER failed=', '')
        if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
        if ($ExpectSends -ge 0 -and $sends -ne $ExpectSends) { throw "the engine took $sends message(s), expected $ExpectSends" }
        if ($SendFail -and $refused -lt 1) { throw 'with -SendFail no message reached the engine to be refused' }
        if ($LoseAnswer -and ($lost -ne 1 -or $repeats -lt 1)) { throw "a lost answer: lost=$lost repeats=$repeats, expected one lost and a repeat" }
        if ($OldEngine -and $unsupported -lt 1) { throw 'with -OldEngine no message tried the repeatable send first' }
        if ($Attach) {
            $puts = @($engineLines | Where-Object { $_ -like 'PUT n=*' }).Count
            $putRefused = @($engineLines | Where-Object { $_ -like 'PUT refused*' }).Count
            $carried = @($engineLines | Where-Object { $_ -like 'SEND n=*attachments=2*' }).Count
            if ($puts -ne 2 -or $putRefused -lt 1 -or $carried -ne 1) {
                throw "attachments: stored=$puts refused=$putRefused message-with-two=$carried; expected 2, at least 1, 1"
            }
        }
        "CHECK ok sends=$sends refused=$refused repeats=$repeats lost=$lost unsupported=$unsupported"
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
