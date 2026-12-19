# Takes pictures of the session feed with code blocks and tool cards, against
# a stand-in engine with code-rich transcripts, never the real one.
#
#   powershell -File scripts\feed-shot.ps1 [-Theme dark|light] [-Out docs\references\shots]
#       [-Steps 'card:-3,card:-5'] [-Name feed-code] [-Shots 3] [-Scroll 700]
#       [-Profile release|debug] [-Size 1600x900] [-Empty]
#
# The window opens the newest turns of a session (`--act=pick:…`) without
# focus, runs -Steps on the feed (`--feed-act`: open cards, scroll), then
# scrolls up -Scroll px between -Shots pictures, saved as
# <Out>\<Name>-<Theme>-<n>.png (<Out>\<Name>-<Theme>.png for one picture).
# Each picture waits for the window's own `FEED step=Dump` line, so a slow
# (debug) build is photographed with its feed open, not by a timer.
# -Empty photographs the window with no session open, once the list is in
# (`ACT step=dump`). -Size sets the window's size (NAVAK_TEST_WINDOW_SIZE).
# A failed tool call is open by itself.
# -Requests: the stand-in agent asks for permissions (`--requests 1`) and the
# window opens the session that asks («Запросы: разрешения»), its card
# under the feed.
# -Media: diffs and pictures (`--feed-media 1`); steps `fold:<n>`,
# `image:<n>` and `close` open a diff's fold and a picture large.
# Needs builds of the chosen profile:
#   cargo build [--release] -p navak-app --bin navak-app --example fake_engine
param(
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [string]$Out = '',
    [string]$Steps = '',
    [string]$Name = 'feed-code',
    [int]$Shots = 3,
    [int]$Scroll = 700,
    [int]$Rows = 40,
    [string]$Pick = 'Переподключение',
    [switch]$Media,
    [ValidateSet('release', 'debug')][string]$Profile = 'release',
    [string]$Size = '',
    [switch]$Empty,
    # Starts the picked session with a turn running and this many messages
    # waiting behind it (`--queue-seed`: the session "Переподключение к движку").
    [int]$Queue = 0,
    [switch]$Requests,
    [int]$TimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root 'docs\references\shots' }
New-Item -ItemType Directory -Force $Out | Out-Null
# NAVAK_BIN_DIR points at a folder holding navak-app.exe and examples\fake_engine.exe
# when the build output is not under this checkout (a shared target directory).
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
$exe = Join-Path $binDir 'navak-app.exe'
$fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
foreach ($path in @($exe, $fakeExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}
if ($Empty) { $Shots = 1 }
if ($Requests) { $Pick = 'Запросы: разрешения' }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-feed-shot-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-feed-shot-$PID"
$appOut = Join-Path $work 'app.out'
$fake = $null
$app = $null

# Waits until the window has printed `$count` lines matching `$pattern`.
function Wait-Lines([string]$pattern, [int]$count) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ($app.HasExited) { throw "the window exited early (code $($app.ExitCode))" }
        if (Test-Path $appOut) {
            $seen = @(Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match $pattern }).Count
            if ($seen -ge $count) { return }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "no '$pattern' line #$count from the window in $TimeoutSeconds s"
}

try {
    # Set before the stand-in engine starts: it writes pictures under NAVAK_HOME,
    # and the window reads them from the same place.
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    if ($Size) { $env:NAVAK_TEST_WINDOW_SIZE = $Size }
    $fakeArgs = @($pipe, '--sessions', 12, '--waiting', $(if ($Requests) { 2 } else { 1 }), '--working', 1, '--feed-rows', $Rows, '--feed-code', 1, '--feed-media', $(if ($Media) { 1 } else { 0 }))
    if ($Queue -gt 0) { $fakeArgs += @('--queue-seed', $Queue) }
    if ($Requests) { $fakeArgs += @('--requests', 1) }
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArgs `
        -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
    Start-Sleep -Milliseconds $(if ($Media) { 4000 } else { 500 })
    if ($Empty) {
        $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", '--act=dump')
    } else {
        # A `dump` after each settle marks the moment a picture may be taken.
        $chain = @()
        if ($Steps) { $chain += $Steps }
        $chain += 'wait:120'
        $chain += 'dump'
        for ($n = 1; $n -lt $Shots; $n++) { $chain += "up:$Scroll"; $chain += 'wait:90'; $chain += 'dump' }
        $chain += 'wait:100000'
        $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "--feed-act=$($chain -join ',')")
    }
    # Hidden: a debug build is a console program, and its console window
    # would otherwise open on the desktop (and be taken for the main window).
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -ArgumentList $arguments `
        -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
    $null = $app.Handle
    for ($n = 1; $n -le $Shots; $n++) {
        if ($Empty) {
            Wait-Lines '^ACT step=dump' 1
            # The list is in; let a few frames draw it.
            Start-Sleep -Seconds 2
        } else {
            Wait-Lines '^FEED step=Dump' $n
        }
        $file = if ($Shots -eq 1) { Join-Path $Out "$Name-$Theme.png" } else { Join-Path $Out "$Name-$Theme-$n.png" }
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $file
    }
    Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match '^FEED|^ACT' } | Select-Object -Last 2
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_TEST_WINDOW_SIZE -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
