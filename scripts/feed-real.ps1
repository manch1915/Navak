#Requires -Version 7
# Measures the session feed on a real Claude Code transcript with the real
# engine.
#
#   pwsh -File scripts\feed-real.ps1 [-Session <uuid>] [-Passes 0]
#
# The engine (`navak-engine`) runs with NAVAK_HOME in a temporary folder and
# a private pipe, so the user's own Navak profile is never touched. It indexes
# the Claude Code history read-only, as it always does; its config points the
# Claude Code executable at a file that does not exist, so nothing here can
# start `claude`. Without -Session the largest transcript under
# `~/.claude/projects` is taken (sub-agent transcripts are skipped).
#
# The window opens that session without focus (`--act=pick-id:<id>`) and
# runs `--bench-feed`: it scrolls up through the whole history (pages load on
# the way), down to the end, steps through every tool card, selects and copies
# 500 rows, follows the end for a while (no stream: nothing is sent), then
# switches to the next session. It prints frame work and interval percentiles
# per phase and its memory; the peaks of private memory of the window and the
# engine are read from outside every 100 ms.
#
# Only session ids, line counts and sizes are printed: never titles, project
# paths or the text of messages. The window and the engine are stopped and
# the temporary folder removed at the end.
#
# The script talks to the engine only through the console client `navak.exe`
# built next to it: the engine answers its owner's calls only from programs of
# its own folder, and `pwsh.exe` is not one. Needs release builds:
#   cargo build --release -p navak-app --bin navak-app -p navak-engine -p navak-cli --locked -j 3
param(
    [string]$Session = '',
    [int]$Passes = 0,
    [string]$Exe = '',
    [string]$EngineExe = '',
    [int]$TimeoutSeconds = 1800
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'target\release\navak-app.exe' }
if (-not $EngineExe) { $EngineExe = Join-Path $root 'target\release\navak-engine.exe' }
$NavakExe = Join-Path (Split-Path -Parent $EngineExe) 'navak.exe'
foreach ($path in @($Exe, $EngineExe, $NavakExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

$projects = if ($env:CLAUDE_CONFIG_DIR) {
    Join-Path $env:CLAUDE_CONFIG_DIR 'projects'
} else {
    Join-Path $env:USERPROFILE '.claude\projects'
}
if (-not (Test-Path $projects)) { throw "no Claude Code history at the usual place" }

# Session transcripts sit one level below `projects`; deeper ones and
# `agent-*.jsonl` belong to sub-agents.
$transcripts = Get-ChildItem $projects -Directory | ForEach-Object {
    Get-ChildItem $_.FullName -File -Filter '*.jsonl'
} | Where-Object { $_.Name -notlike 'agent-*' }
$file = if ($Session) {
    $transcripts | Where-Object { $_.BaseName -eq $Session } | Select-Object -First 1
} else {
    $transcripts | Sort-Object Length -Descending | Select-Object -First 1
}
if (-not $file) { throw "no transcript of session $Session" }
$Session = $file.BaseName

function Get-LineCount([string]$path) {
    $buffer = [byte[]]::new(4MB)
    $stream = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
    $count = 0
    try {
        while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $at = 0
            while (($at = [Array]::IndexOf($buffer, [byte]10, $at, $read - $at)) -ge 0) {
                $count++
                $at++
            }
        }
    } finally { $stream.Dispose() }
    $count
}

'SESSION id={0} lines={1} size_mb={2:N1} transcripts={3}' -f `
    $Session, (Get-LineCount $file.FullName), ($file.Length / 1MB), $transcripts.Count

# One call of the console client against this script's engine (NAVAK_PIPE,
# NAVAK_HOME); never starts an engine of its own. Its error text may quote what
# the engine read, so only the exit code is reported.
function Invoke-Navak([string[]]$arguments) {
    $output = & $NavakExe --no-autostart @arguments 2>$null
    if ($LASTEXITCODE -ne 0) { throw "navak $($arguments -join ' ') failed with code $LASTEXITCODE" }
    $output -join "`n"
}

function Wait-Engine($engine) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        & $NavakExe --no-autostart engine status --json *> $null
        if ($LASTEXITCODE -eq 0) { return }
        if ($engine.HasExited) { throw "the engine stopped with code $($engine.ExitCode)" }
        if ($clock.Elapsed.TotalSeconds -gt 30) { throw 'the engine did not answer' }
        Start-Sleep -Milliseconds 200
    }
}

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-feed-real-$PID"
$navakHome = Join-Path $work 'home'
New-Item -ItemType Directory -Force (Join-Path $navakHome 'config') | Out-Null
$pipeName = "navak-feed-real-$PID"
# A path that does not exist: no session of this engine can start `claude`.
$noClaude = Join-Path $work 'no-claude\claude.exe'
@"
schema_version = 4
[claude]
path = '$noClaude'
[history]
rescan_minutes = 0
projects_dir = '$projects'
[notifications]
enabled = false
[search]
enabled = false
"@ | Set-Content -Encoding utf8NoBOM (Join-Path $navakHome 'config\config.toml')

$engine = $null
$app = $null
try {
    # Before the engine starts: its database, logs and pictures go to the
    # temporary folder, never the user's profile, and it serves this pipe only.
    $env:NAVAK_HOME = $navakHome
    $env:NAVAK_PIPE = "\\.\pipe\$pipeName"
    $engine = Start-Process -FilePath $EngineExe -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput (Join-Path $work 'engine.out') -RedirectStandardError (Join-Path $work 'engine.err')
    $null = $engine.Handle

    Wait-Engine $engine
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $scan = Invoke-Navak @('history', 'rescan', '--json') | ConvertFrom-Json
    $indexMs = $clock.ElapsedMilliseconds
    $total = (Invoke-Navak @('sessions', '--origin', 'imported', '--limit', '1', '--json') |
        ConvertFrom-Json -Depth 64).total
    $found = Invoke-Navak @('sessions', '--origin', 'imported', '--agent-session-id', $Session, '--json') |
        ConvertFrom-Json -Depth 64
    $target = @($found.sessions | ForEach-Object { $_.id }) | Select-Object -First 1
    'INDEX scanned={0} sessions={1} took_ms={2}' -f $scan.scanned, $total, $indexMs
    if (-not $target) { throw "the engine did not index session $Session" }
    $engine.Refresh()
    $engineIndexed = $engine.PrivateMemorySize64

    if ($Passes -gt 0) { $env:NAVAK_BENCH_PASSES = $Passes }
    $arguments = @('--no-focus', '--no-engine-start', '--theme=dark', "--act=pick-id:$target", '--bench-feed')
    $appOut = Join-Path $work 'app.out'
    $app = Start-Process -FilePath $Exe -PassThru -ArgumentList $arguments `
        -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
    $null = $app.Handle

    $peak = 0
    $enginePeak = 0
    $engineSetPeak = 0
    $lastLook = 0
    $seen = 0
    $phases = [Collections.Generic.List[string]]::new()
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (-not $app.HasExited -and $clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $app.Refresh()
        $engine.Refresh()
        try { $peak = [Math]::Max($peak, $app.PrivateMemorySize64) } catch { }
        try {
            $enginePeak = [Math]::Max($enginePeak, $engine.PrivateMemorySize64)
            $engineSetPeak = [Math]::Max($engineSetPeak, $engine.WorkingSet64)
        } catch { }
        if ($engine.HasExited) { throw "the engine stopped with code $($engine.ExitCode)" }
        if ($clock.ElapsedMilliseconds - $lastLook -ge 1000 -and (Test-Path $appOut)) {
            $lastLook = $clock.ElapsedMilliseconds
            # When each phase ended, by the first time its line was seen.
            foreach ($line in (Get-Content $appOut -Encoding UTF8 | Select-Object -Skip $seen)) {
                $seen++
                if ($line -match '^(BENCH \w+|ACT step)') {
                    $phases.Add(('TIME {0} at_s={1:N0}' -f $Matches[1], $clock.Elapsed.TotalSeconds))
                }
            }
            # The session is not in the window's list: the bench would never start.
            if (Select-String -Path $appOut -Pattern '^ACT note=' -Quiet) { break }
        }
        Start-Sleep -Milliseconds 100
    }
    $finished = $app.HasExited
    # ACT lines name the session by id only; the rest are numbers.
    Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match '^(BENCH|RESULT|MEMORY|OWNERS|ACT note)' }
    $phases
    'PEAK private_mb={0:N1}' -f ($peak / 1MB)
    'ENGINE indexed_private_mb={0:N1} peak_private_mb={1:N1} peak_working_set_mb={2:N1}' -f `
        ($engineIndexed / 1MB), ($enginePeak / 1MB), ($engineSetPeak / 1MB)
    if (-not $finished) { throw "the measurement did not finish in $TimeoutSeconds s" }
    "session=$Session exe=$Exe engine=$EngineExe passes=$Passes seconds=$([int]$clock.Elapsed.TotalSeconds)"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($engine -and -not $engine.HasExited) {
        try {
            & $NavakExe --no-autostart engine stop *> $null
            $null = $engine.WaitForExit(10000)
        } catch { }
        if (-not $engine.HasExited) { Stop-Process -Id $engine.Id -Confirm:$false }
    }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_BENCH_PASSES -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
