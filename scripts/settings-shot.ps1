# Takes pictures of the settings screen, a new session's lists and the
# window's empty states, against a stand-in engine (or none), never the real
# one, without the window ever coming to the front.
#
#   powershell -File scripts\settings-shot.ps1 [-Scenes 'settings:appearance,first-run']
#       [-Themes 'dark,light'] [-Sizes '1440x900,1100x800'] [-Out .local\shots\settings]
#
# Scenes:
#   settings:<section>  the settings screen at that section (appearance, keys,
#                       updates, startup, providers): NAVAK_TEST_SETTINGS, waits
#                       for the window's `SETTINGS open` line;
#   settings:devices    two paired devices, including a revoked grant;
#   pairing:scan, pairing:review, pairing:ended   local owner consent with a fixture phone;
#   pairing:theme       status of a linked computer from the stand-in engine;
#   settings:telegram   a candidate waiting for local confirmation;
#   telegram-voice-form a linked chat with the proposed recording destination and
#                       transcription model visible before enabling voice messages;
#   providers-form      the providers section with the form of a new custom
#                       provider open, filled with made-up text
#                       (NAVAK_TEST_PROVIDER_FORM);
#   providers-ok        the providers section with every provider connected
#                       (`--providers-ok 1`);
#   providers-no-codex  the providers section on a machine without Codex
#                       (`--codex-missing 1`): waits for the window's line that
#                       Codex is not installed, and fails on any error line about
#                       Codex in the window's output (`CHECK ok no-codex-errors`);
#   providers-acp       the providers section with one agent added through
#                       "Other agent (ACP)" (`--acp-agent 1`);
#   new-session         a new session's agent list (`Ctrl+N` through the
#                       palette check), waits for its `PALETTE` dump;
#   artifacts:list, artifacts:source, artifacts:compare, artifacts:publication, artifacts:diagram
#                       the two fixture documents, the latest source, and its diff;
#                       each waits for the corresponding rendered frame.
#   first-run           a stand-in engine with no session at all;
#   no-cli              the same, and it finds no agent CLI (`--no-cli 1`);
#   engine-down         no engine on the pipe and none started.
# Pictures are saved as <Out>\<scene>-<width>-<theme>.png (`:` becomes `-`).
# The foreground window is compared before and after each run; a change
# fails the script.
# Needs debug builds of navak-app and the stand-in engine in NAVAK_BIN_DIR
# (or target\debug).
param(
    [string]$Scenes = 'settings:appearance,settings:keys,settings:updates,settings:startup,new-session,first-run,no-cli,engine-down',
    [string]$Themes = 'dark,light',
    [string]$Sizes = '1440x900,1100x800',
    [string]$Out = '',
    [int]$TimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
# Off screen, no taskbar button, no activation (navak-app reads this).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots\settings' }
New-Item -ItemType Directory -Force $Out | Out-Null
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root 'target\debug' }
$exe = Join-Path $binDir 'navak-app.exe'
$fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
foreach ($path in @($exe, $fakeExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakSettingsFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'@

function Wait-Line([System.Diagnostics.Process]$app, [string]$file, [string]$pattern, [string]$failure = '') {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ($app.HasExited) { throw "the window exited early (code $($app.ExitCode))" }
        if (Test-Path $file) {
            if ($failure) {
                $failed = Select-String -LiteralPath $file -Pattern $failure | Select-Object -First 1
                if ($failed) { throw $failed.Line }
            }
            if (Select-String -LiteralPath $file -Pattern $pattern -Quiet) { return }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "no '$pattern' line from the window in $TimeoutSeconds s"
}

function Shoot([string]$scene, [string]$theme, [string]$size) {
    $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    $workName = "navak-settings-shot-$PID-$([guid]::NewGuid().ToString('N'))"
    $work = Join-Path $temp $workName
    New-Item -ItemType Directory -Path $work | Out-Null
    $pipe = "\\.\pipe\navak-settings-shot-$PID"
    $appOut = Join-Path $work 'app.out'
    $fake = $null
    $app = $null
    $width = ($size -split 'x')[0]
    $file = Join-Path $Out ("{0}-{1}-{2}.png" -f ($scene -replace ':', '-'), $width, $theme)
    $front = [NavakSettingsFront]::GetForegroundWindow()
    $previousShot = $env:NAVAK_SHOT_ARTIFACTS
    $previousPairing = $env:NAVAK_TEST_DEVICE_PAIRING
    try {
        $env:NAVAK_PIPE = $pipe
        $env:NAVAK_HOME = Join-Path $work 'home'
        $env:NAVAK_TEST_WINDOW_SIZE = $size
        # A name of its own: reading the startup section never sees Navak's real entry.
        $env:NAVAK_AUTOSTART_VALUE = 'NavakSettingsShot'
        Remove-Item Env:NAVAK_TEST_SETTINGS, Env:NAVAK_TEST_PROVIDER_FORM, Env:NAVAK_TEST_TELEGRAM_SCENE, Env:NAVAK_SHOT_ARTIFACTS -ErrorAction SilentlyContinue
        Remove-Item Env:NAVAK_TEST_DEVICE_PAIRING -ErrorAction SilentlyContinue
        $fakeArgs = @($pipe, '--sessions', 12, '--waiting', 1, '--working', 1)
        $arguments = @('--no-focus', '--no-engine-start', "--theme=$theme")
        $wait = $null
        $failure = $null
        switch -Regex ($scene) {
            '^artifacts:(list|source|compare|publication|diagram)$' {
                $mode = $Matches[1]
                $env:NAVAK_SHOT_ARTIFACTS = $mode
                $fakeArgs = @($pipe, '--sessions', 1, '--waiting', 0, '--working', 0)
                $arguments += '--offscreen'
                $wait = "^ARTIFACTS $mode ready$"
                $failure = '^ARTIFACTS \w+ failed:'
            }
            '^pairing:(scan|review|ended|theme)$' {
                $env:NAVAK_TEST_DEVICE_PAIRING = $Matches[1]
                $env:NAVAK_TEST_SETTINGS = 'devices'
                $arguments += '--act=dump'
                $wait = "^DEVICES pairing $env:NAVAK_TEST_DEVICE_PAIRING ready$"
            }
            '^settings:(.+)$' {
                $env:NAVAK_TEST_SETTINGS = $Matches[1]
                $arguments += '--act=dump'
                $wait = '^SETTINGS open'
                if ($env:NAVAK_TEST_SETTINGS -eq 'devices') { $wait = '^DEVICES fixture ready$' }
                if ($env:NAVAK_TEST_SETTINGS -eq 'telegram') {
                    $env:NAVAK_TEST_TELEGRAM_SCENE = 'candidate'
                    $wait = '^TELEGRAM candidate ready$'
                }
            }
            '^telegram-voice-form$' {
                $env:NAVAK_TEST_SETTINGS = 'telegram'
                $env:NAVAK_TEST_TELEGRAM_SCENE = 'voice'
                $fakeArgs += @('--telegram-linked', 1)
                $arguments += '--act=dump'
                $wait = '^TELEGRAM voice-form ready$'
            }
            '^providers-form$' {
                $env:NAVAK_TEST_SETTINGS = 'providers'
                $env:NAVAK_TEST_PROVIDER_FORM = '1'
                $arguments += '--act=dump'
                $wait = '^SETTINGS open'
            }
            '^providers-(ok|no-codex|acp)$' {
                $env:NAVAK_TEST_SETTINGS = 'providers'
                $arguments += '--act=dump'
                switch ($Matches[1]) {
                    'ok' { $fakeArgs += @('--providers-ok', 1); $wait = '^PROVIDERS .*agents=' }
                    'no-codex' { $fakeArgs += @('--codex-missing', 1); $wait = '^PROVIDERS .*codex:not_installed.*agents=' }
                    'acp' { $fakeArgs += @('--acp-agent', 1); $wait = '^PROVIDERS .*opencode:Ready:unguarded' }
                }
            }
            '^new-session$' {
                $arguments += '--palette-act=key:ctrl-n,wait:90,dump,wait:100000'
                $wait = '^PALETTE .*'
            }
            '^first-run$' {
                $fakeArgs = @($pipe, '--sessions', 0, '--waiting', 0, '--working', 0)
                $arguments += '--act=dump'
                $wait = '^ACT step=dump'
            }
            '^no-cli$' {
                $fakeArgs = @($pipe, '--sessions', 0, '--waiting', 0, '--working', 0, '--no-cli', 1)
                $arguments += '--act=dump'
                $wait = '^ACT step=dump'
            }
            '^engine-down$' { $fakeArgs = $null }
            default { throw "unknown scene: $scene" }
        }
        if ($fakeArgs) {
            $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden -ArgumentList $fakeArgs `
                -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
            if ($failure) { Wait-Line $fake (Join-Path $work 'fake.out') '^fake engine listening on ' }
            else { Start-Sleep -Milliseconds 500 }
        }
        # Hidden: a debug build is a console program.
        $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -ArgumentList $arguments `
            -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
        $null = $app.Handle
        if ($wait) { Wait-Line $app $appOut $wait $failure } else { Start-Sleep -Seconds 6 }
        # Let the answers (agents, the sign-in entry) come and a few frames draw.
        if (-not $failure) { Start-Sleep -Seconds 3 }
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $file | Out-Null
        if ($scene -eq 'providers-no-codex') {
            $said = Get-Content $appOut, (Join-Path $work 'app.err') -ErrorAction SilentlyContinue |
                Where-Object { $_ -match '(?i)codex' -and $_ -match '(?i)\b(error|failed|panic)' }
            if ($said) { throw ("error lines about Codex:`n" + ($said -join "`n")) }
            "CHECK ok providers-no-codex no-codex-errors"
        }
        "saved $file"
    } finally {
        if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
        if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
        Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_TEST_WINDOW_SIZE, Env:NAVAK_TEST_SETTINGS, Env:NAVAK_TEST_PROVIDER_FORM, Env:NAVAK_TEST_TELEGRAM_SCENE, Env:NAVAK_AUTOSTART_VALUE -ErrorAction SilentlyContinue
        $env:NAVAK_SHOT_ARTIFACTS = $previousShot
        $env:NAVAK_TEST_DEVICE_PAIRING = $previousPairing
        Start-Sleep -Milliseconds 300
        $resolvedWork = (Resolve-Path -LiteralPath $work).Path
        if ($resolvedWork -ne [IO.Path]::GetFullPath((Join-Path $temp $workName))) { throw "unexpected cleanup path: $resolvedWork" }
        Remove-Item -LiteralPath $resolvedWork -Recurse -Force -ErrorAction SilentlyContinue
        $after = [NavakSettingsFront]::GetForegroundWindow()
        if ($after -ne $front) { throw "the foreground window changed during '$scene': $front -> $after" }
    }
}

foreach ($scene in ($Scenes -split ',')) {
    foreach ($theme in ($Themes -split ',')) {
        foreach ($size in ($Sizes -split ',')) {
            Shoot $scene.Trim() $theme.Trim() $size.Trim()
        }
    }
}
"front unchanged"
