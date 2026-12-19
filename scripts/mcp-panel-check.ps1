# Opens the MCP panel against a stand-in engine and drives it from the
# keyboard: the status bar count before the panel opens, the panel with its
# profiles, a server's journal, a slow restart (the interface keeps moving
# while it runs), a stop and a release of an exclusive server's lease, then
# closes the panel. Fails (throws) when an expectation of the steps is
# missed or the engine saw other actions than the steps make. Optionally
# photographs the window with the panel open.
#
#   pwsh -File scripts\mcp-panel-check.ps1 [-Theme dark|light] [-Shot out.png]
#       [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#
# Starts `examples/fake_engine.exe` (`MCP op=` lines name servers only),
# opens the window with `--act=pick:<Pick>` and `--panel-act=<Steps>`, no
# focus, no engine start; prints the window's PANEL lines and the engine's
# MCP lines; stops both. With -Shot the steps stop with a journal open.
param(
    [string]$Pick = 'Ревью',
    [string]$Steps = '',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$RestartMs = 3000,
    [int]$Seconds = 180
)

# Servers by name: browser (exclusive, held), context7 (running),
# docs-search (back-off), github (waits for a call), postgres (running),
# telegram (failed): four of six work.
$panelSteps = @(
    'until:mcp=ready', 'expect:summary=4/6', 'expect:open=-', 'expect:polls=0', 'dump',
    'key:ctrl-alt-m', 'until:profiles=4', 'expect:open=mcp', 'expect:focus=panel', 'expect:server=browser', 'dump',
    'server:telegram', 'key:enter', 'until:journal=6', 'expect:expanded=telegram', 'dump'
)
$afterShot = @(
    # A restart runs for seconds; the panel keeps answering meanwhile.
    'key:r', 'until:running=restart', 'dump',
    'key:up', 'expect:server=postgres', 'expect:running=-', 'dump',
    'server:telegram', 'until:outcome=done(restart)', 'until:state=running', 'until:summary=5/6', 'dump',
    # A second press after it ended restarts again only on purpose: not here.
    'server:context7', 'key:s', 'until:outcome=done(stop)', 'until:state=stopped', 'dump',
    'server:browser', 'key:l', 'until:outcome=done(release)', 'dump',
    'key:escape', 'until:open=-', 'expect:focus=other', 'dump',
    # The keys open and close it from anywhere.
    'key:ctrl-alt-b', 'until:open=mcp', 'key:ctrl-alt-m', 'until:open=-', 'dump',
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

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-mcp-panel-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-mcp-panel-check-$PID"
$fake = $null
$app = $null
try {
    # Set before the stand-in engine starts, so both use one data directory.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--mcp-restart-ms', $RestartMs)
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
    $lines | Where-Object { $_ -like 'PANEL*' }
    Start-Sleep -Milliseconds 300
    $engineLines = @(Get-Content $fakeOut -Encoding UTF8 | Where-Object { $_ -like 'MCP*' })
    $engineLines
    $failedLine = $lines | Where-Object { $_ -like 'PANEL failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no PANEL failed= line' }
    $failed = [int]($failedLine -replace '^PANEL failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if (-not $Shot) {
        # What the engine must have seen, once each: no action lost, none doubled.
        $expected = [ordered]@{
            'MCP op=restart server=telegram'          = 1
            'MCP op=restarted server=telegram'        = 1
            'MCP op=stop server=context7'             = 1
            'MCP op=release server=browser held=true' = 1
        }
        foreach ($pattern in $expected.Keys) {
            $count = @($engineLines | Where-Object { $_ -eq $pattern }).Count
            if ($count -ne $expected[$pattern]) { throw "the engine saw '$pattern' $count time(s), expected $($expected[$pattern])" }
        }
        if ($engineLines.Count -ne 4) { throw "the engine saw $($engineLines.Count) actions, expected 4" }
        "CHECK ok actions=3 restart_ms=$RestartMs"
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
