# Shows the window's scenes of a session's files, of a handoff to another
# agent and of Codex's servers in the MCP panel, against the real engine and
# its fake agents, from the keyboard, and optionally photographs each: the
# tree of a repository with git marks and an ignored folder, a source file
# in the viewer with colours, the quick search, a binary file's stub, the
# handoff dialog with the engine's summary, and the MCP panel's profiles
# with the Codex block. Fails (throws) when an expectation of the steps is
# missed.
#
#   pwsh -File scripts\files-check.ps1 [-Scene tree|viewer|search|binary|handoff|mcp-codex]
#       [-Theme dark|light] [-Shot out.png] [-TargetDir C:\Projects\navak\target] [-Profile release]
#
# Makes a temporary git repository (`src/main.rs`, `src/lib/util.rs`, a
# changed `README.md`, an untracked `notes.txt`, an ignored `target/`),
# starts `navak-engine.exe` on a pipe and home of its own with
# `examples/fake_agent.exe` as Claude Code and `examples/fake_codex.exe` as
# Codex, creates the session `Alpha` there with `navak new`, opens the
# window with `--act=pick:Alpha` and `--files-act`, `--handoff-act` or
# `--panel-act`, no focus, no engine start; prints the check's lines; stops
# everything it started. With -Shot the steps stop on the scene and the
# window is photographed.
param(
    [ValidateSet('tree', 'viewer', 'search', 'binary', 'handoff', 'mcp-codex')]
    [string]$Scene = 'tree',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Seconds = 180
)

$scenes = @{
    'tree'      = @{
        Prefix = 'FILES'
        Flag   = 'files'
        Steps  = @('key:ctrl-alt-e', 'until:has=src', 'search:src', 'key:right', 'until:has=main.rs',
            'key:down', 'key:right', 'until:has=util.rs', 'expect:watched=3', 'dump')
    }
    'viewer'    = @{
        Prefix = 'FILES'
        Flag   = 'files'
        Steps  = @('key:ctrl-alt-e', 'until:has=src', 'search:src', 'key:right', 'until:has=main.rs',
            'wait:90', 'search:main', 'key:enter', 'until:viewer=text', 'key:down', 'key:down', 'wait:30', 'dump')
    }
    'search'    = @{
        Prefix = 'FILES'
        Flag   = 'files'
        Steps  = @('key:ctrl-alt-e', 'until:has=src', 'search:not', 'expect:name=notes.txt', 'dump')
    }
    'binary'    = @{
        Prefix = 'FILES'
        Flag   = 'files'
        Steps  = @('key:ctrl-alt-e', 'until:has=logo.png', 'search:logo', 'key:enter', 'until:viewer=binary', 'dump')
    }
    'handoff'   = @{
        Prefix = 'HANDOFF'
        Flag   = 'handoff'
        Steps  = @('key:ctrl-alt-t', 'until:step=agent', 'agent:codex', 'until:step=preview', 'wait:30', 'dump')
    }
    'mcp-codex' = @{
        Prefix = 'PANEL'
        Flag   = 'panel'
        Steps  = @('until:mcp=ready', 'key:ctrl-alt-m', 'until:open=mcp', 'wait:30', 'dump')
    }
}
$plan = $scenes[$Scene]

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
# NAVAK_BIN_DIR names one folder holding every program below (a shared
# build folder copied out per checkout).
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $TargetDir $Profile }
$exe = Join-Path $binDir 'navak-app.exe'
$engineExe = Join-Path $binDir 'navak-engine.exe'
$cliExe = Join-Path $binDir 'navak.exe'
$fakeAgent = Join-Path $binDir 'examples\fake_agent.exe'
$fakeCodex = Join-Path $binDir 'examples\fake_codex.exe'
foreach ($path in @($exe, $engineExe, $cliExe, $fakeAgent, $fakeCodex)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-files-check-$PID"
$home_ = Join-Path $work 'home'
$repo = Join-Path $work 'repo'
New-Item -ItemType Directory -Force $home_, $repo, (Join-Path $home_ 'config') | Out-Null
$pipe = "\\.\pipe\navak-files-check-$PID"
$engine = $null
$app = $null

function Invoke-Git([string[]]$GitArgs) {
    & git -c core.autocrlf=false -c core.fsmonitor=false -C $repo @GitArgs
    if ($LASTEXITCODE -ne 0) { throw "git $($GitArgs -join ' ') failed" }
}

try {
    # The agents: private copies of the fakes, so only their processes are ours.
    $agent = Join-Path $work "fake-files-$PID.exe"
    Copy-Item $fakeAgent $agent
    $codex = Join-Path $work "fake-codex-files-$PID.exe"
    Copy-Item $fakeCodex $codex
    $projects = Join-Path $work 'no-history'
    New-Item -ItemType Directory -Force -Path $projects | Out-Null
    $config = "schema_version = 4`n[sessions]`nidle_sleep_seconds = 3600`n[claude]`npath = '$agent'`n" +
        "[notifications]`nenabled = false`n[tray]`nenabled = false`n[search]`nenabled = false`n" +
        # An empty folder of its own: the engine must not read the user's real session history.
        "[history]`nrescan_minutes = 0`nprojects_dir = '$projects'`n"
    Set-Content -Path (Join-Path $home_ 'config\config.toml') -Value $config -Encoding UTF8

    # The repository: sources, a changed and an untracked file, an ignored folder.
    Invoke-Git @('init', '-q', '-b', 'main')
    Invoke-Git @('config', 'user.name', 'Navak Check')
    Invoke-Git @('config', 'user.email', 'check@example.invalid')
    New-Item -ItemType Directory -Force (Join-Path $repo 'src\lib'), (Join-Path $repo 'target') | Out-Null
    $main = "use std::io;`n`n/// Says hello.`nfn main() -> io::Result<()> {`n    let name = `"Navak`";`n" +
        "    println!(`"hello, {name}`");`n    // 42 is the answer.`n    let answer: u32 = 42;`n" +
        "    assert_eq!(answer, 42);`n    Ok(())`n}`n"
    [IO.File]::WriteAllText((Join-Path $repo 'src\main.rs'), $main)
    [IO.File]::WriteAllText((Join-Path $repo 'src\lib\util.rs'), "pub fn twice(x: u32) -> u32 {`n    x * 2`n}`n")
    [IO.File]::WriteAllText((Join-Path $repo 'README.md'), "# Work`n")
    [IO.File]::WriteAllText((Join-Path $repo '.gitignore'), "target/`n")
    [IO.File]::WriteAllBytes((Join-Path $repo 'logo.png'), [byte[]](0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13))
    Invoke-Git @('add', '.')
    Invoke-Git @('commit', '-q', '-m', 'start')
    [IO.File]::WriteAllText((Join-Path $repo 'README.md'), "# Work`n`nChanged since the commit.`n")
    [IO.File]::WriteAllText((Join-Path $repo 'notes.txt'), "not tracked`n")
    [IO.File]::WriteAllText((Join-Path $repo 'target\out.bin'), "build output`n")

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
    & $cliExe new --cwd $repo --title Alpha --no-follow 'hello, please look at src/main.rs' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'navak new failed' }

    $out = Join-Path $work 'app.out'
    $tail = @()
    if (-not $Shot) { $tail = @('quit') }
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", '"--act=pick:Alpha"',
        "`"--$($plan.Flag)-act=$(($plan.Steps + $tail) -join ',')`"")
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -RedirectStandardOutput $out -ArgumentList $arguments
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
    "CHECK ok scene=$Scene theme=$Theme shot=$Shot"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($engine -and -not $engine.HasExited) { Stop-Process -Id $engine.Id -Confirm:$false }
    Get-Process | Where-Object { $_.Path -and $_.Path -like "$work*" } | Stop-Process -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_CODEX -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
