# Shows the window's scenes of a session's changes against the real engine
# and its fake agent, from the keyboard, and optionally photographs each:
# the diff of a file with two hunks, a comment being written under a line,
# a reject armed for its second press, the git tab, the removal report of a
# session's worktree with unsaved files, and the folder list of a new
# session that offers a worktree; the `files` scene changes two more files
# and stops on a comment written under a line of the diff, for a picture of
# a list of files beside an open diff. Fails (throws) when an expectation of
# the steps is missed, or when the foreground window changed during the run.
#
#   pwsh -File scripts\changes-check.ps1 [-Scene diff|comment|files|reject|git|removal|new-worktree]
#       [-Theme dark|light] [-Shot out.png] [-TargetDir C:\Projects\navak\target] [-Profile release]
#
# Makes a temporary git repository with `a.txt` (two hunks of changes after
# the first commit), starts `navak-engine.exe` on a pipe and home of its
# own with `examples/fake_agent.exe` as Claude Code, creates the session
# `Alpha` there with `navak new` (in a worktree of its own for the removal
# scene), opens the window with `--act=pick:Alpha` and `--changes-act` (or
# `--palette-act`), no focus, no engine start; prints the CHANGES or PALETTE
# lines; stops everything it started. With -Shot the steps stop on the
# scene and the window is photographed.
param(
    [ValidateSet('diff', 'comment', 'files', 'reject', 'git', 'gh', 'removal', 'new-worktree')]
    [string]$Scene = 'diff',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Seconds = 180
)

$scenes = @{
    'diff'         = @{
        Prefix = 'CHANGES'
        Steps  = @('key:ctrl-alt-d', 'until:files=1', 'until:rows=10', 'key:n', 'expect:row=hunk', 'dump')
    }
    'comment'      = @{
        Prefix = 'CHANGES'
        Steps  = @(
            'key:ctrl-alt-d', 'until:files=1', 'key:down', 'key:down', 'key:c', 'comment:keep the old name here',
            'until:comments=1', 'key:n', 'key:down', 'key:down', 'key:c', 'expect:composing=true', 'dump'
        )
    }
    'files'        = @{
        Prefix = 'CHANGES'
        More   = $true
        Steps  = @(
            'key:ctrl-alt-d', 'until:files=4', 'key:down', 'key:down', 'key:c', 'comment:keep the old name here',
            'until:comments=1', 'key:down', 'wait:30', 'dump'
        )
    }
    'reject'       = @{
        Prefix = 'CHANGES'
        Steps  = @('key:ctrl-alt-d', 'until:files=1', 'key:n', 'key:x', 'expect:armed=true', 'expect:notice=confirm', 'dump')
    }
    'git'          = @{
        Prefix = 'CHANGES'
        More   = $true
        Steps  = @('key:ctrl-alt-c', 'until:open=git', 'until:branches=1', 'expect:dirty=true', 'wait:30', 'dump')
    }
    # The GitHub row: "Create PR" only puts an entry in the outbox.
    'gh'           = @{
        Prefix = 'CHANGES'
        More   = $true
        Steps  = @('key:ctrl-alt-c', 'until:open=git', 'until:branches=1', 'key:p', 'wait:90', 'dump')
    }
    'removal'      = @{
        Prefix   = 'CHANGES'
        Worktree = $true
        Steps    = @('until:worktrees=1', 'remove', 'until:removal=unclean', 'key:enter', 'expect:removal=armed', 'dump')
    }
    'new-worktree' = @{
        Prefix  = 'PALETTE'
        Palette = @(
            'until:palette=closed', 'key:ctrl-n', 'until:picker=new-session-agents', 'pick:agent:claude',
            'until:picker=new-session-folders', 'wait:90', 'dump'
        )
    }
}
$plan = $scenes[$Scene]

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakChangesFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
}
'@
$frontBefore = [NavakChangesFront]::GetForegroundWindow()
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
$engineExe = Join-Path $TargetDir "$Profile\navak-engine.exe"
$cliExe = Join-Path $TargetDir "$Profile\navak.exe"
$fakeAgent = Join-Path $TargetDir "$Profile\examples\fake_agent.exe"
foreach ($path in @($exe, $engineExe, $cliExe, $fakeAgent)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-changes-check-$PID"
$home_ = Join-Path $work 'home'
$repo = Join-Path $work 'repo'
New-Item -ItemType Directory -Force $home_, $repo, (Join-Path $home_ 'config') | Out-Null
$pipe = "\\.\pipe\navak-changes-check-$PID"
$engine = $null
$app = $null

function Invoke-Git([string[]]$GitArgs) {
    & git -c core.autocrlf=false -c core.fsmonitor=false -C $repo @GitArgs
    if ($LASTEXITCODE -ne 0) { throw "git $($GitArgs -join ' ') failed" }
}

try {
    # The agent: a private copy of the fake, so only its processes are ours.
    $agent = Join-Path $work "fake-changes-$PID.exe"
    Copy-Item $fakeAgent $agent
    $projects = Join-Path $work 'no-history'
    New-Item -ItemType Directory -Force -Path $projects | Out-Null
    $config = "schema_version = 4`n[sessions]`nidle_sleep_seconds = 3600`n[claude]`npath = '$agent'`n" +
        "[notifications]`nenabled = false`n[tray]`nenabled = false`n[search]`nenabled = false`n" +
        # An empty folder of its own: the engine must not read the user's real session history.
        "[history]`nrescan_minutes = 0`nprojects_dir = '$projects'`n"
    Set-Content -Path (Join-Path $home_ 'config\config.toml') -Value $config -Encoding UTF8

    # The repository: a file of twelve lines, committed, then changed in two
    # places far apart, so the diff has two hunks.
    Invoke-Git @('init', '-q', '-b', 'main')
    Invoke-Git @('config', 'user.name', 'Navak Check')
    Invoke-Git @('config', 'user.email', 'check@example.invalid')
    $lines = 1..12 | ForEach-Object { "line $_" }
    [IO.File]::WriteAllText((Join-Path $repo 'a.txt'), (($lines -join "`n") + "`n"))
    [IO.File]::WriteAllText((Join-Path $repo 'notes.md'), "# Notes`n")
    if ($plan.More) {
        New-Item -ItemType Directory -Force (Join-Path $repo 'src') | Out-Null
        [IO.File]::WriteAllText((Join-Path $repo 'src\parser.rs'), "fn parse() {}`n")
    }
    Invoke-Git @('add', '.')
    Invoke-Git @('commit', '-q', '-m', 'start')

    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = $home_
    $engine = Start-Process -FilePath $engineExe -PassThru -WindowStyle Hidden -ArgumentList @('--foreground') `
        -RedirectStandardError (Join-Path $work 'engine.err')
    $deadline = (Get-Date).AddSeconds(30)
    while ($true) {
        & $cliExe engine status *> $null
        if ($LASTEXITCODE -eq 0) { break }
        if ((Get-Date) -gt $deadline) { throw 'the engine did not answer' }
        Start-Sleep -Milliseconds 200
    }
    $new = @('new', '--cwd', $repo, '--title', 'Alpha', '--no-follow')
    if ($plan.Worktree) { $new += '--worktree' }
    $new += 'hello'
    & $cliExe @new | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'navak new failed' }
    # The changes the agent would have made, in the session's folder.
    $folder = $repo
    if ($plan.Worktree) {
        $listed = & $cliExe worktree list --json | ConvertFrom-Json
        $folder = @($listed.worktrees)[0].path
    }
    $lines[1] = 'line 2, renamed'
    $lines[10] = 'line 11, changed'
    [IO.File]::WriteAllText((Join-Path $folder 'a.txt'), (($lines -join "`n") + "`nline 13`n"))
    [IO.File]::WriteAllText((Join-Path $folder 'draft.txt'), "not saved anywhere`n")
    if ($plan.More) {
        [IO.File]::WriteAllText((Join-Path $folder 'notes.md'), "# Notes`n`nThe parser keeps the old name.`n")
        [IO.File]::WriteAllText((Join-Path $folder 'src\parser.rs'), "fn parse(input: &str) -> usize {`n    input.len()`n}`n")
    }

    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme")
    $tail = @()
    if (-not $Shot) { $tail = @('quit') }
    if ($plan.Prefix -eq 'PALETTE') {
        $arguments += "`"--palette-act=$(($plan.Palette + $tail) -join ',')`""
    } else {
        $arguments += '"--act=pick:Alpha"'
        $arguments += "`"--changes-act=$(($plan.Steps + $tail) -join ',')`""
    }
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    $done = "$($plan.Prefix) done"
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
    $failedLine = $output | Where-Object { $_ -like "$($plan.Prefix) failed=*" } | Select-Object -Last 1
    if ($failedLine) {
        $failed = [int]($failedLine -replace "^$($plan.Prefix) failed=", '')
        if ($failed -gt 0) { throw "$failed expectation(s) of the $($plan.Prefix) steps were not met" }
    }
    $frontAfter = [NavakChangesFront]::GetForegroundWindow()
    if ($frontAfter -ne $frontBefore) {
        $owner = 0
        [void][NavakChangesFront]::GetWindowThreadProcessId($frontAfter, [ref]$owner)
        $name = (Get-Process -Id $owner -ErrorAction SilentlyContinue).ProcessName
        throw "the foreground window changed during the run: $frontBefore -> $frontAfter ($name, pid $owner)"
    }
    "CHECK ok scene=$Scene theme=$Theme shot=$Shot"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($engine -and -not $engine.HasExited) { Stop-Process -Id $engine.Id -Confirm:$false }
    Get-Process | Where-Object { $_.Path -and $_.Path -like "$work*" } | Stop-Process -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
