# Takes pictures of the screens opened from the keyboard over the main window:
# the command palette and the keys screen, the history search, the limits,
# the scheduled tasks, the turn's task list, the outbox and the check of
# changes in the changes panel. Runs against a stand-in
# engine with fixed data for each of them, never the real one.
#
#   pwsh -File scripts\screens-shot.ps1 -Scene palette|history|limits|schedule|tasks|outbox|review
#       [-Theme dark|light] [-Size 1440x900] [-Out .local\shots] [-Name r1]
#       [-Profile debug|release]
#
# The window opens a session (`--act=pick:…`) off screen, without focus and
# without a taskbar button (NAVAK_TEST_OFFSCREEN), runs the scene's steps
# through the palette check (`--palette-act`) and photographs itself after
# each `dump`, saved as <Out>\<Name>-<Scene>-<n>-<Theme>-<Size>.png. The
# foreground window is compared before and after: a change fails the run.
# NAVAK_BIN_DIR points at a folder holding navak-app.exe and
# examples\fake_engine.exe when the build is not under this checkout.
param(
    [Parameter(Mandatory)][ValidateSet('palette', 'history', 'limits', 'schedule', 'tasks', 'outbox', 'outbox-editor', 'review', 'skills', 'memory', 'instructions', 'acp', 'dictation')][string]$Scene,
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [string]$Size = '1440x900',
    [string]$Out = '',
    [string]$Name = 'screens',
    [string]$Pick = 'Переподключение',
    [ValidateSet('release', 'debug')][string]$Profile = 'debug',
    [int]$TimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots' }
New-Item -ItemType Directory -Force $Out | Out-Null
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
$exe = Join-Path $binDir 'navak-app.exe'
$fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakScreensFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'@

$open = 'until:palette=closed,wait:60'
$steps = switch ($Scene) {
    'dictation' {
        "$open,focus:field,key:ctrl-k,until:palette=open,pick:composer::ToggleDictation," +
        'until:voice=recording,dump,wait:200,key:escape,until:voice=idle,expect:draft_bytes=0,' +
        'key:ctrl-k,until:palette=open,pick:composer::ToggleDictation,until:voice=recording,' +
        'key:ctrl-k,until:palette=open,pick:composer::ToggleDictation,until:voice=idle,' +
        'expect:draft_bytes=29,expect:sent=0,dump,wait:200,quit'
    }
    'palette' {
        "$open,focus:field,key:ctrl-k,until:palette=open,wait:40,dump,wait:200," +
        'type:сес,wait:40,dump,wait:200,' +
        'type:xyzqw,wait:40,dump,wait:200,' +
        'key:escape,key:escape,until:palette=closed,key:ctrl-/,until:keys=open,wait:40,dump,wait:200,quit'
    }
    'history' {
        "$open,key:ctrl-shift-f,wait:60,dump,wait:200," +
        'history:reconnect,wait:90,dump,wait:200,' +
        'key:down,key:down,key:alt-d,wait:90,dump,wait:200,quit'
    }
    'limits' { "$open,key:ctrl-alt-l,wait:90,dump,wait:200,quit" }
    # The installed skills, then the catalog's face (`type:` writes into the message
    # field, not the catalog's).
    'skills' {
        "$open,key:ctrl-alt-k,wait:120,dump,wait:200," +
        'key:tab,wait:60,dump,wait:200,quit'
    }
    # The notes, then one note read.
    'memory' {
        "$open,key:ctrl-alt-n,wait:120,dump,wait:200," +
        'key:enter,wait:120,dump,wait:200,quit'
    }
    'instructions' { "$open,key:ctrl-alt-i,wait:150,dump,wait:200,quit" }
    # A new session's agents with the row of another agent (ACP), its command typed, the check's answer.
    'acp' {
        "$open,key:ctrl-n,until:palette=open,wait:90,dump,wait:200," +
        'pick:acp,wait:60,type:opencode acp,wait:40,dump,wait:200,' +
        'pick:acp,wait:150,dump,wait:200,quit'
    }
    'schedule' {
        "$open,key:ctrl-shift-j,wait:90,dump,wait:200," +
        'key:down,key:down,key:down,wait:60,dump,wait:200,' +
        'key:n,wait:60,dump,wait:200,quit'
    }
    'tasks' { "$open,focus:feed,key:ctrl-t,wait:60,dump,wait:200,quit" }
    # A push, a letter through MCP and a chat message wait; the journal
    # holds a sent push, a letter whose outcome is unknown and a rejected
    # pull request. One Enter arms the send (never a second one).
    'outbox' {
        "$open,key:ctrl-shift-o,wait:120,dump,wait:200," +
        'key:enter,wait:30,dump,wait:200,' +
        'key:down,wait:90,dump,wait:200,' +
        'key:down,wait:90,dump,wait:200,' +
        'key:down,wait:90,dump,wait:200,' +
        'key:down,wait:90,dump,wait:200,quit'
    }
    'outbox-editor' {
        "$open,key:ctrl-shift-o,wait:120,key:down,wait:90,key:e,wait:60,dump,wait:200," +
        'key:tab,key:tab,key:tab,wait:60,dump,wait:200,key:escape,wait:60,dump,wait:200,quit'
    }
    # The estimate, the earlier checks, a report with its findings.
    'review' {
        "$open,key:ctrl-alt-v,wait:120,dump,wait:200," +
        'key:escape,wait:90,dump,wait:200,' +
        'key:enter,wait:120,dump,wait:200,' +
        'key:down,wait:30,dump,wait:200,quit'
    }
}

$scratchRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd([IO.Path]::DirectorySeparatorChar)
$scratchName = "navak-screens-shot-$PID-$([guid]::NewGuid().ToString('N'))"
$work = Join-Path $scratchRoot $scratchName
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-screens-shot-$PID"
$appOut = Join-Path $work 'app.out'
$fake = $null
$app = $null
$frontBefore = [NavakScreensFront]::GetForegroundWindow()
$files = @()
function Close-FixtureProcess([Diagnostics.Process]$Child) {
    if ($null -eq $Child) { return }
    try {
        if (!$Child.HasExited) {
            try { $Child.Kill() } catch { if (!$Child.HasExited) { throw } }
        }
        if (!$Child.WaitForExit(5000)) { throw "The screenshot process did not exit." }
    } finally { $Child.Dispose() }
}
try {
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    if ($Size) { $env:NAVAK_TEST_WINDOW_SIZE = $Size }
    $fakeArgs = @($pipe, '--sessions', 12, '--waiting', 1, '--working', 1, '--feed-rows', 40, '--feed-code', 1, '--tasks', 7)
    if ($Scene -eq 'dictation') {
        if (-not $PSBoundParameters.ContainsKey('Pick')) { $Pick = 'Codex auto' }
        $fakeArgs = @($pipe, '--sessions', 0, '--waiting', 0, '--working', 0, '--codex', 1, '--voice-fixture', 1)
    }
    if ($Scene -in @('outbox', 'outbox-editor', 'review')) { $fakeArgs += @('--outward', 1) }
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden -ArgumentList $fakeArgs `
        -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
    $null = $fake.Handle
    Start-Sleep -Milliseconds 500
    $arguments = @('--offscreen', '--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--palette-act=$steps`"")
    # Hidden: a debug build is a console program and its console would show.
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -ArgumentList $arguments `
        -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
    $null = $app.Handle
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $taken = 0
    while ($true) {
        if ((Get-Date) -gt $deadline) { throw "the steps did not finish in $TimeoutSeconds s" }
        $lines = if (Test-Path $appOut) { @(Get-Content $appOut -Encoding UTF8) } else { @() }
        $dumps = @($lines | Where-Object { $_ -like 'PALETTE step=Dump*' }).Count
        if ($dumps -gt $taken) {
            Start-Sleep -Milliseconds 1200
            $taken += 1
            $file = Join-Path $Out "$Name-$Scene-$taken-$Theme-$Size.png"
            & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $file
            $files += $file
            continue
        }
        if ($lines | Where-Object { $_ -like 'PALETTE done*' }) { break }
        if ($app.HasExited) { break }
        Start-Sleep -Milliseconds 200
    }
    $lines | Where-Object { $_ -like 'PALETTE expect_failed*' -or $_ -like 'PALETTE failed=*' }
    if ($Scene -eq 'dictation' -and ('PALETTE failed=0' -notin $lines -or $files.Count -ne 2)) {
        throw 'Dictation did not complete both offscreen checks.'
    }
    if ($Scene -eq 'outbox-editor' -and ('PALETTE failed=0' -notin $lines -or $files.Count -ne 3)) {
        throw 'The outbox editor did not complete its three offscreen views.'
    }
} finally {
    try { Close-FixtureProcess $app } finally { Close-FixtureProcess $fake }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_TEST_WINDOW_SIZE -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    $ownedWork = (Resolve-Path -LiteralPath $work).Path
    if ([IO.Path]::GetDirectoryName($ownedWork) -ne $scratchRoot -or [IO.Path]::GetFileName($ownedWork) -ne $scratchName) {
        throw 'Unexpected screenshot working directory.'
    }
    Remove-Item -LiteralPath $ownedWork -Recurse -Force -ErrorAction SilentlyContinue
}
$frontAfter = [NavakScreensFront]::GetForegroundWindow()
if ($frontAfter -ne $frontBefore) { throw "the foreground window changed during the run: $frontBefore -> $frontAfter" }
$files
"front unchanged ($frontBefore)"
