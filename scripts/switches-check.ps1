# Opens a session against a stand-in engine and drives the switches under the
# message field from the keyboard: the agent menu (Codex greyed, the agent
# fixed after the first message), the effort, the permission mode (from the
# next start), a model change that moves the agent out of `auto`, the
# no-prompts mode that takes a second press, an MCP profile that applies on
# waking and one the engine refuses (the previous one stays, the reason
# shows). Fails (throws) when an expectation of the steps is missed or the
# engine saw other changes than the steps make. Optionally photographs the
# window with a menu open.
#
#   pwsh -File scripts\switches-check.ps1 [-Pick Ревью] [-Steps <steps>] [-Theme dark|light] [-Shot out.png]
#       [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#
# Starts `examples/fake_engine.exe` (`SWITCH op=` lines name values, never a
# message), opens the window with `--act=pick:<Pick>` and
# `--switches-act=<Steps>`, no focus, no engine start; prints the window's
# SWITCH and ACT lines and the engine's SWITCH lines; stops both. With
# -Shot the default steps stop with the mode menu open.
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

# `expect:` checks the next printed line: each group ends with `dump`.
$switchSteps = @(
    'focus', 'until:focus=field',
    # The agent: chosen before the first message; Codex greyed: a new session is needed.
    'key:ctrl-shift-g', 'until:menu=agent', 'expect:rows=claude*/codex!AgentChangeUnsupported', 'expect:focus=menu', 'dump',
    'key:escape', 'until:menu=-', 'expect:focus=field', 'dump',
    # The effort, from the model menu at its levels; no cost warning yet.
    'key:ctrl-shift-e', 'until:status=ready', 'expect:selected=effort:high', 'expect:cost=false', 'dump',
    'row:effort:medium', 'key:enter', 'until:effort=medium', 'expect:note_model=-', 'expect:focus=field', 'dump',
    # A mode the engine takes from the next start says so.
    'key:ctrl-shift-m', 'until:menu=mode', 'row:plan', 'key:enter', 'until:mode=plan', 'expect:note_mode=NextStart', 'dump',
    'key:ctrl-shift-m', 'until:menu=mode', 'row:auto', 'key:enter', 'until:mode=auto',
    # Haiku does not take auto: the agent moves to default, said at the mode.
    'key:ctrl-shift-l', 'until:menu=model', 'row:haiku', 'key:enter', 'until:model=haiku',
    'until:mode=default', 'expect:note_mode=ModeChanged(default)', 'dump',
    # No prompts takes a second press.
    'key:ctrl-shift-m', 'until:menu=mode', 'row:bypassPermissions', 'key:enter', 'expect:armed=true', 'expect:pending=-', 'dump'
)
$afterShot = @(
    'key:enter', 'until:mode=bypassPermissions', 'until:pending=-',
    # A profile applies when the session wakes; a refused one keeps it.
    'key:ctrl-shift-s', 'until:menu=mcp', 'expect:selected=mcp:default', 'dump', 'row:mcp:web', 'key:enter',
    'until:mcp=web', 'expect:note_mcp=OnWake', 'dump',
    'key:ctrl-shift-s', 'until:menu=mcp', 'row:mcp:gone', 'key:enter', 'until:note_mcp=Failed(Rejected)', 'expect:mcp=web', 'dump',
    # The first message fixes the agent; a model change now warns of its cost.
    'type:привет', 'key:enter', 'until:sent=1', 'expect:agent_locked=true', 'dump',
    'key:ctrl-shift-g', 'expect:menu=-', 'dump',
    'key:ctrl-shift-l', 'until:menu=model', 'expect:cost=true', 'dump', 'key:escape', 'until:focus=field',
    'quit'
)
if (-not $Steps) {
    if ($Shot) { $Steps = ($switchSteps -join ',') }
    else { $Steps = (($switchSteps + $afterShot) -join ',') }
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

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-switches-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-switches-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4)
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--switches-act=$Steps`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'SWITCH done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    if ($Shot) {
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'SWITCH*' -or $_ -like 'ACT*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'SWITCH*' })
    $engineLines
    $failedLine = $lines | Where-Object { $_ -like 'SWITCH failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no SWITCH failed= line' }
    $failed = [int]($failedLine -replace '^SWITCH failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if (-not $Shot) {
        # What the engine must have seen, once each: no change lost, none doubled.
        $expected = [ordered]@{
            'SWITCH op=configure session=* model=sonnet effort=medium mode=auto mcp=- moved=false'          = 2
            'SWITCH op=configure session=* model=sonnet effort=medium mode=plan mcp=- moved=false'          = 1
            'SWITCH op=configure session=* model=haiku effort=medium mode=default mcp=- moved=true'         = 1
            'SWITCH op=configure session=* model=haiku effort=medium mode=bypassPermissions mcp=- moved='   = 1
            'SWITCH op=configure session=* model=haiku effort=medium mode=bypassPermissions mcp=web moved=' = 1
            'SWITCH op=configure session=* refused=profile'                                                 = 1
            'SWITCH op=models '                                                                              = 1
        }
        foreach ($pattern in $expected.Keys) {
            $count = @($engineLines | Where-Object { $_ -like "$pattern*" }).Count
            if ($count -ne $expected[$pattern]) { throw "the engine saw '$pattern' $count time(s), expected $($expected[$pattern])" }
        }
        $changes = @($engineLines | Where-Object { $_ -like 'SWITCH op=configure*' }).Count
        if ($changes -ne 7) { throw "the engine saw $changes changes, expected 7" }
        "CHECK ok changes=6 refused=1"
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
