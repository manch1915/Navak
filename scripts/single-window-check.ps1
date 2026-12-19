# One window per engine pipe: a second start gives way and the first window
# takes the request the notification-area icon would have written; a window on
# another pipe runs next to it. Prints CHECK ok or throws.
#
#   pwsh -File scripts\single-window-check.ps1 [-Raise] [-Request 'new-session'] [-Profile release] [-TargetDir <dir>]
#
# Every window gets a home and a pipe of its own, with --no-engine-start, so
# the owner's window and engine are never touched. Without -Raise the windows
# also run with --no-focus and never take the front.
#
# -Raise: the first window runs without --no-focus and is minimised before the
# second start; the check then wants it restored (not minimised) afterwards,
# and prints whether it reached the front or only flashed in the taskbar
# (Windows decides that, see SetForegroundWindow).
param(
    [switch]$Raise,
    [string]$Request = 'session 0f1e2d3c-aaaa-4bbb-8ccc-123456789abc',
    [string]$Profile = 'release',
    [int]$Seconds = 90,
    [string]$TargetDir = ''
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
if (-not (Test-Path $exe)) { throw "build first: $exe" }

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakSingle {
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'@

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-single-window-$PID"
$started = @()

function New-Install([string]$name) {
    $dir = Join-Path $work $name
    New-Item -ItemType Directory -Force (Join-Path $dir 'config'), (Join-Path $dir 'data') | Out-Null
    Set-Content -Encoding utf8NoBOM -Path (Join-Path $dir 'config\config.toml') -Value "schema_version = 4`n[tray]`nenabled = false`n[search]`nenabled = false"
    @{ Home = $dir; Pipe = "\\.\pipe\navak-single-window-$name-$PID" }
}

function Start-Window($install, [string]$name, [bool]$focus) {
    $env:NAVAK_HOME = $install.Home
    $env:NAVAK_PIPE = $install.Pipe
    $out = Join-Path $install.Home "$name-stdout.txt"
    $arguments = @('--no-engine-start')
    if (-not $focus) { $arguments += '--no-focus' }
    $p = Start-Process -FilePath $exe -ArgumentList $arguments -PassThru `
        -RedirectStandardOutput $out -RedirectStandardError "$out.err"
    $null = $p.Handle
    $script:started += $p
    @{ Process = $p; Out = $out }
}

function Wait-Line($window, [string]$line) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path $window.Out) -and (Get-Content $window.Out | Where-Object { $_.Trim() -eq $line })) { return }
        if ($window.Process.HasExited) { throw "window exited before '$line': $(Get-Content "$($window.Out).err" -Raw)" }
        Start-Sleep -Milliseconds 100
    }
    throw "no '$line' within $Seconds s"
}

try {
    $a = New-Install 'a'
    $first = Start-Window $a 'first' $Raise.IsPresent
    Wait-Line $first 'WINDOW_REQUEST start open'
    "first window pid=$($first.Process.Id)"

    $handle = [IntPtr]::Zero
    if ($Raise) {
        $first.Process.Refresh()
        $handle = $first.Process.MainWindowHandle
        if ($handle -eq [IntPtr]::Zero) { throw 'the first window has no main window' }
        [void][NavakSingle]::ShowWindow($handle, 6) # SW_MINIMIZE
        Start-Sleep -Milliseconds 300
        if (-not [NavakSingle]::IsIconic($handle)) { throw 'could not minimise the first window' }
    }

    $named = Get-Content $first.Out | Where-Object { $_ -match '^WINDOW_REQUEST file (\S+)\s*$' } | Select-Object -First 1
    if (-not $named) { throw 'the first window did not name its request file' }
    $requestFile = Join-Path $a.Home "data\$($named -replace '^WINDOW_REQUEST file (\S+)\s*$', '$1')"
    Set-Content -Encoding utf8NoBOM -NoNewline -Path $requestFile -Value "$Request`n"
    $second = Start-Window $a 'second' $false
    if (-not $second.Process.WaitForExit(30000)) { throw 'the second start did not give way: it opened a window' }
    if ($second.Process.ExitCode -ne 0) { throw "the second start exited with $($second.Process.ExitCode)" }
    if ((Get-Content $second.Out -Raw) -match 'WINDOW_REQUEST') { throw 'the second start opened a window' }
    "second start gave way, exit=0"

    $kind = ($Request.Trim() -split ' ')[0]
    if ($kind -notin @('open', 'session', 'new-session')) { $kind = 'open' }
    Wait-Line $first "WINDOW_REQUEST show $kind"
    $deadline = (Get-Date).AddSeconds(10)
    while ((Test-Path $requestFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (Test-Path $requestFile) { throw 'the request file was not taken' }
    "first window took: show $kind"

    if ($Raise) {
        Start-Sleep -Milliseconds 800
        if ([NavakSingle]::IsIconic($handle)) { throw 'the first window is still minimised' }
        $front = [NavakSingle]::GetForegroundWindow() -eq $handle
        "restored=true front=$front (false means Windows refused and the taskbar button flashes)"
    }

    $b = New-Install 'b'
    $beside = Start-Window $b 'beside' $false
    Wait-Line $beside 'WINDOW_REQUEST start open'
    if ($first.Process.HasExited -or $beside.Process.HasExited) { throw 'two pipes did not get two windows' }
    "window on another pipe pid=$($beside.Process.Id), both running"
    'CHECK ok'
} finally {
    foreach ($p in $started) { if (-not $p.HasExited) { $p.Kill(); $p.WaitForExit(5000) | Out-Null } }
    Remove-Item Env:NAVAK_HOME, Env:NAVAK_PIPE -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
