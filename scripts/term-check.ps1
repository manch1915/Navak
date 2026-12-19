# Shows the window's scenes of a session's terminal and of the handoff's
# secret warning, against the real engine and its fake agent, from the
# keyboard, and optionally photographs each: a PowerShell prompt after `dir`,
# a cmd terminal with an echo, coloured output, a shell that exited with its
# «Open again», a multi-line paste waiting for its yes, keyboard selection,
# the handoff dialog warning about a secret in the summary, and `demo`: two
# tabs, a cmd with a short prompt that lists the folder and echoes a line,
# with no path on screen. Fails (throws) when an expectation of the steps is
# missed, or when the foreground window changed during the run.
#
#   pwsh -NoProfile -File scripts\term-check.ps1 [-Scene prompt|cmd|colors|exited|paste|select|handoff-secret|demo]
#       [-Theme dark|light] [-Shot out.png] [-TargetDir C:\Projects\navak\target] [-Profile release]
#
# Makes a temporary folder with a couple of files, starts `navak-engine.exe`
# on a pipe and home of its own with `examples/fake_agent.exe` as Claude Code
# and `examples/fake_codex.exe` as Codex, creates the session `Alpha` there
# with `navak new`, opens the window with `--act=pick:Alpha` and
# `--term-act` (or `--handoff-act`), no focus, no engine start; prints the
# check's lines; stops everything it started. With -Shot the steps stop on the
# scene and the window is photographed. The terminal's shells are killed with
# the engine (they live in its job object).
param(
    [ValidateSet('prompt', 'cmd', 'colors', 'exited', 'paste', 'select', 'handoff-secret', 'demo')]
    [string]$Scene = 'prompt',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Seconds = 180
)

# `+` is a space in a typed step; `^-` is a plain `-` to cmd.
$scenes = @{
    'prompt'         = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'expect:focus=grid', 'type:dir', 'key:enter',
            'until:has=notes.txt', 'wait:30', 'dump')
    }
    'cmd'            = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'new:cmd', 'until:shell=cmd', 'until:based=true',
            'type:echo+navak^-term^-ok', 'key:enter', 'until:has=navak-term-ok', 'expect:tabs=2', 'wait:30', 'dump')
    }
    'colors'         = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true',
            'type:Write-Host+red+-ForegroundColor+Red;+Write-Host+green+-ForegroundColor+Green+-BackgroundColor+DarkBlue;+Write-Host+https://example.com/docs',
            'key:enter', 'until:has=example.com/docs', 'wait:30', 'dump')
    }
    'exited'         = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'type:exit+3', 'key:enter', 'until:exited=3', 'wait:30', 'dump')
    }
    'paste'          = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'new:cmd', 'until:shell=cmd', 'until:based=true',
            'paste:echo+one/echo+two/echo+three', 'expect:paste=3', 'wait:30', 'dump')
    }
    'select'         = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'new:cmd', 'until:shell=cmd', 'until:based=true',
            'type:echo+selected+text', 'key:enter', 'until:has=selected', 'key:ctrl-shift-m', 'expect:marking=true',
            'key:up', 'key:left', 'key:left', 'key:left', 'key:left', 'wait:30', 'dump')
    }
    'demo'           = @{
        Prefix = 'TERM'
        Flag   = 'term'
        Steps  = @('key:ctrl-`', 'until:based=true', 'new:cmd', 'until:shell=cmd', 'until:based=true',
            'type:prompt+$G$S', 'key:enter', 'type:cls', 'key:enter', 'wait:20', 'type:dir+/b', 'key:enter',
            'until:has=notes.txt', 'type:echo+build+finished', 'key:enter', 'until:has=finished', 'wait:30', 'dump')
    }
    'handoff-secret' = @{
        Prefix = 'HANDOFF'
        Flag   = 'handoff'
        Steps  = @('key:ctrl-alt-t', 'until:step=agent', 'agent:codex', 'until:step=preview', 'expect:secret=true',
            'wait:30', 'dump')
    }
}
$plan = $scenes[$Scene]

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakTermFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
}
'@
$frontBefore = [NavakTermFront]::GetForegroundWindow()
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
$engineExe = Join-Path $TargetDir "$Profile\navak-engine.exe"
$cliExe = Join-Path $TargetDir "$Profile\navak.exe"
$fakeAgent = Join-Path $TargetDir "$Profile\examples\fake_agent.exe"
$fakeCodex = Join-Path $TargetDir "$Profile\examples\fake_codex.exe"
foreach ($path in @($exe, $engineExe, $cliExe, $fakeAgent, $fakeCodex)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) ("navak-term-check-" + [Guid]::NewGuid().ToString("N"))
$home_ = Join-Path $work 'home'
$folder = Join-Path $work 'work'
New-Item -ItemType Directory -Force $home_, $folder, (Join-Path $home_ 'config') | Out-Null
$pipe = "\\.\pipe\navak-term-check-$PID"
$engine = $null
$app = $null

$previousEnv = @{}
foreach ($key in @('USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME',
        'NAVAK_SECRET_PREFIX', 'NAVAK_TEST_TERMINAL_NO_PROFILE', 'NAVAK_TEST_OFFSCREEN', 'NAVAK_PIPE', 'NAVAK_HOME', 'NAVAK_CODEX')) {
    $previousEnv[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}

try {
    $env:NAVAK_TEST_OFFSCREEN = '1'
    # The agents: private copies of the fakes, so only their processes are ours.
    $agent = Join-Path $work "fake-term-$PID.exe"
    Copy-Item $fakeAgent $agent
    $codex = Join-Path $work "fake-codex-term-$PID.exe"
    Copy-Item $fakeCodex $codex
    $projects = Join-Path $work 'no-history'
    New-Item -ItemType Directory -Force -Path $projects | Out-Null
    $config = "schema_version = 4`n[sessions]`nidle_sleep_seconds = 3600`n[claude]`npath = '$agent'`n" +
        "[notifications]`nenabled = false`n[tray]`nenabled = false`n[search]`nenabled = false`n" +
        # An empty folder of its own: the engine must not read the user's real session history.
        "[history]`nrescan_minutes = 0`nprojects_dir = '$projects'`n"
    Set-Content -Path (Join-Path $home_ 'config\config.toml') -Value $config -Encoding UTF8
    [IO.File]::WriteAllText((Join-Path $folder 'README.md'), "# Work`n")
    [IO.File]::WriteAllText((Join-Path $folder 'notes.txt'), "notes`n")

    $env:USERPROFILE = [IO.Directory]::CreateDirectory((Join-Path $work 'user')).FullName
    $env:HOME = $env:USERPROFILE
    $env:APPDATA = [IO.Directory]::CreateDirectory((Join-Path $env:USERPROFILE 'AppData/Roaming')).FullName
    $env:LOCALAPPDATA = [IO.Directory]::CreateDirectory((Join-Path $env:USERPROFILE 'AppData/Local')).FullName
    $env:CLAUDE_CONFIG_DIR = [IO.Directory]::CreateDirectory((Join-Path $work 'fake-claude-config')).FullName
    $env:CODEX_HOME = [IO.Directory]::CreateDirectory((Join-Path $work 'fake-codex-config')).FullName
    [IO.File]::WriteAllText((Join-Path $env:CLAUDE_CONFIG_DIR 'signed-in.fake'), '')
    [IO.File]::WriteAllText((Join-Path $env:CODEX_HOME 'signed-in.fake'), '')
    $env:NAVAK_SECRET_PREFIX = "NavakTest/term-$PID/"
    $env:NAVAK_TEST_TERMINAL_NO_PROFILE = '1'
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = $home_
    $env:NAVAK_CODEX = $codex
    $engine = Start-Process -FilePath $engineExe -PassThru -WindowStyle Hidden -ArgumentList @('--foreground') `
        -RedirectStandardError (Join-Path $work 'engine.err')
    $deadline = (Get-Date).AddSeconds(30)
    while ($true) {
        & $cliExe engine status *> $null
        if ($LASTEXITCODE -eq 0) { break }
        if ((Get-Date) -gt $deadline) { throw 'the engine did not answer' }
        Start-Sleep -Milliseconds 200
    }
    # The first message is the task of a handoff's summary: for the secret
    # scene it carries a value the engine takes for a key.
    $first = 'hello, please look at notes.txt'
    if ($Scene -eq 'handoff-secret') { $first = 'deploy with API_KEY=sk-live-0123456789abcdef0123456789' }
    & $cliExe new --cwd $folder --title Alpha --no-follow $first | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'navak new failed' }

    $out = Join-Path $work 'app.out'
    $tail = @()
    if (-not $Shot) { $tail = @('quit') }
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", '"--act=pick:Alpha"',
        "`"--$($plan.Flag)-act=$(($plan.Steps + $tail) -join ',')`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    $done = "$($plan.Prefix) step=Dump"
    if (-not $Shot) { $done = "$($plan.Prefix) done" }
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern $done -SimpleMatch -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $output = Get-Content $out -Encoding UTF8
    $output | Where-Object { $_ -like "$($plan.Prefix)*" }
    $missed = $output | Where-Object { $_ -like "$($plan.Prefix) expect_failed*" }
    if ($missed) { throw "expectations of the $($plan.Prefix) steps were not met" }
    $failedLine = $output | Where-Object { $_ -like "$($plan.Prefix) failed=*" } | Select-Object -Last 1
    if ($failedLine) {
        $failed = [int]($failedLine -replace "^$($plan.Prefix) failed=", '')
        if ($failed -gt 0) { throw "$failed expectation(s) of the $($plan.Prefix) steps were not met" }
    }
    $frontAfter = [NavakTermFront]::GetForegroundWindow()
    if ($frontAfter -ne $frontBefore) {
        $owner = 0
        [void][NavakTermFront]::GetWindowThreadProcessId($frontAfter, [ref]$owner)
        $name = (Get-Process -Id $owner -ErrorAction SilentlyContinue).ProcessName
        throw "the foreground window changed during the run: $frontBefore -> $frontAfter ($name, pid $owner)"
    }
    "CHECK ok scene=$Scene theme=$Theme shot=$Shot"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($engine -and -not $engine.HasExited) { Stop-Process -Id $engine.Id -Confirm:$false }
    Get-Process | Where-Object { $_.Path -and $_.Path -like "$work*" } | Stop-Process -Confirm:$false -ErrorAction SilentlyContinue
    foreach ($key in $previousEnv.Keys) {
        [Environment]::SetEnvironmentVariable($key, $previousEnv[$key], 'Process')
    }
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
