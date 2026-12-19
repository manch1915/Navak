# Takes pictures of the side panels and their windows against stand-ins,
# never the real engine of the user or a real agent: the MCP panel, the
# resources panel (with a session's actions, or with the kill confirmation),
# the tool rules (list, check of a command, the card of a new rule) and the
# files panel (tree, viewer).
#
#   pwsh -File scripts\panels-shot.ps1 -Scene mcp|mcp-import|mcp-connections|browser-missing|browser-unreadable|browser-installed|browser-preview|resources|resources-kill|rules-list|rules-check|rules-form|files-tree|files-viewer
#       [-Theme dark|light] [-Size 1440x900] [-Out .local\shots\panels] [-Name panels]
#       [-Profile release|debug] [-Pick <session title>] [-Codex]
#
# The picture is <Out>\<Name>-<Scene>-<Theme>-<Size>.png. NAVAK_BIN_DIR names a
# folder holding navak-app.exe and examples\fake_engine.exe (and, for the
# files scenes, navak-engine.exe, navak.exe, examples\fake_agent.exe and
# examples\fake_codex.exe) when the build is not under this checkout.
#
# The window opens off screen, without activation and without a console
# window; the script compares the foreground window before and after the
# run and fails when it changed.
param(
    [Parameter(Mandatory)]
    [ValidateSet('mcp', 'mcp-import', 'mcp-connections', 'browser-missing', 'browser-unreadable', 'browser-installed', 'browser-preview', 'resources', 'resources-kill', 'resources-process', 'rules-list', 'rules-check', 'rules-form', 'files-tree', 'files-viewer')]
    [string]$Scene,
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [string]$Size = '1440x900',
    [string]$Out = '',
    [string]$Name = 'panels',
    [ValidateSet('release', 'debug')][string]$Profile = 'debug',
    [int]$Seconds = 180,
    # The session to open; with -Codex the stand-in lists its Codex sessions
    # too (one of them in full access, the dangerous mode).
    [string]$Pick = 'Ревью',
    [switch]$Codex
)

$ErrorActionPreference = 'Stop'
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots\panels' }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$shot = Join-Path $Out "$Name-$Scene-$Theme-$Size.png"

Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakPanelsFront {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'@
$frontBefore = [NavakPanelsFront]::GetForegroundWindow()

if ($Scene -like 'files-*') {
    $env:NAVAK_TEST_WINDOW_SIZE = $Size
    try {
        & (Join-Path $PSScriptRoot 'files-check.ps1') -Scene ($Scene -replace '^files-', '') -Theme $Theme `
            -Shot $shot -Profile $Profile -Seconds $Seconds
    } finally {
        Remove-Item Env:NAVAK_TEST_WINDOW_SIZE -ErrorAction SilentlyContinue
    }
} else {
    $binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
    $exe = Join-Path $binDir 'navak-app.exe'
    $fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
    foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

    # Servers by name: browser (exclusive, held), context7 (running),
    # docs-search (back-off), github (waits for a call), postgres (running),
    # telegram (failed).
    $mcpSteps = @('until:mcp=ready', 'key:ctrl-alt-m', 'until:profiles=4', 'server:telegram', 'key:enter',
        'until:journal=6', 'dump')
    $resSteps = @('until:mcp=ready', 'key:ctrl-alt-u', 'until:fresh=fresh', 'session', 'key:right', 'dump')
    $plans = @{
        'mcp'            = @{ Flag = 'panel'; Prefix = 'PANEL'; Steps = $mcpSteps; Fake = @('--waiting', 3, '--working', 4) }
        'mcp-import'     = @{ Flag = 'panel'; Prefix = 'PANEL'; Fake = @('--waiting', 3, '--working', 4)
            Steps = @('until:mcp=ready', 'key:ctrl-alt-m', 'until:import=ready', 'key:i', 'until:import=listed',
                'expect:panel_focus=true', 'dump', 'key:escape', 'until:import=ready', 'expect:panel_focus=true', 'dump',
                'key:i', 'until:import=listed', 'expect:panel_focus=true', 'dump')
        }
        'mcp-connections' = @{ Flag = 'panel'; Prefix = 'PANEL'; Fake = @('--waiting', 3, '--working', 4)
            Steps = @('until:mcp=ready', 'key:ctrl-alt-m', 'until:open=mcp', 'key:c', 'until:connection=some(idle)',
                'expect:panel_focus=true', 'key:escape', 'until:connection=none', 'expect:open=mcp',
                'expect:panel_focus=true', 'key:c', 'until:connection=some(idle)', 'dump')
        }
        'resources'      = @{ Flag = 'panel'; Prefix = 'PANEL'; Steps = $resSteps; Fake = @('--waiting', 3, '--working', 6) }
        'resources-kill' = @{ Flag = 'panel'; Prefix = 'PANEL'; Fake = @('--waiting', 3, '--working', 6)
            Steps = $resSteps + @('key:delete', 'until:confirming=true', 'dump')
        }
        'resources-process' = @{ Flag = 'panel'; Prefix = 'PANEL'; Fake = @('--waiting', 3, '--working', 6)
            Steps = $resSteps + @('key:down', 'key:down', 'key:delete', 'until:confirming=true', 'dump')
        }
        'rules-list'     = @{ Prefix = 'RULES'; Steps = @('open', 'until:read', 'down', 'down', 'wait:60', 'focus', 'wait:10', 'dump') }
        'rules-check'    = @{ Prefix = 'RULES'; Steps = @('open', 'until:read', 'check:git push --force origin main', 'until:answered', 'dump') }
        'rules-form'     = @{ Prefix = 'RULES'; Steps = @('open', 'until:read', 'down', 'down', 'edit', 'dump') }
    }
    $plan = $plans[$Scene]
    if ($Scene -like 'browser-*') {
        $previousRuntime = $env:NAVAK_TEST_WEBVIEW_RUNTIME
        $runtime = if ($Scene -eq 'browser-preview') { 'installed' } else { $Scene.Substring('browser-'.Length) }
        $openBrowser = @('key:ctrl-k', 'until:palette=open', 'type:webview2', 'until:hits=1', 'key:enter',
            'until:last=side_panel::showbrowserpanel', 'until:panel_tab=browser', "until:runtime=$runtime")
        $tabChecks = @('key:tab', 'until:header=browser', 'key:left', 'until:header=resources',
            'expect:panel_tab=browser', 'key:space', 'until:panel_tab=resources', 'expect:header=resources',
            'key:right', 'until:header=browser', 'key:enter', 'until:panel_tab=browser', "until:runtime=$runtime")
        $controlChecks = @(switch ($runtime) {
            'missing' { 'key:tab', 'until:runtime_control=download', 'key:enter' }
            'unreadable' { 'key:tab', 'until:runtime_control=retry', 'key:enter', 'until:runtime=unreadable' }
        })
        if ($Scene -eq 'browser-preview') {
            $controlChecks = @('until:preview_rows=1', 'key:tab', 'until:preview_focused=true',
                'key:pagedown', 'expect:preview_focused=true', 'dump')
        }
        $plan = @{ Flag = 'palette'; Prefix = 'PALETTE'; Steps = $openBrowser + $tabChecks + $controlChecks +
            @('key:escape', 'until:panel_tab=-') + $openBrowser + @('dump') }
    }
    $work = Join-Path ([IO.Path]::GetTempPath()) "navak-panels-shot-$PID"
    New-Item -ItemType Directory -Force $work | Out-Null
    $pipe = "\\.\pipe\navak-panels-shot-$PID"
    $fake = $null
    $app = $null
    try {
        if ($Scene -like 'browser-*') { $env:NAVAK_TEST_WEBVIEW_RUNTIME = $runtime }
        $env:NAVAK_PIPE = $pipe
        $env:NAVAK_HOME = Join-Path $work 'home'
        $env:NAVAK_TEST_WINDOW_SIZE = $Size
        $fakeArguments = @($pipe, '--sessions', 40)
        if ($plan.Fake) { $fakeArguments += $plan.Fake } else { $fakeArguments += @('--waiting', 2, '--working', 3) }
        if ($plan.Prefix -eq 'RULES') { $fakeArguments += @('--rules', 1) }
        if ($Codex) { $fakeArguments += @('--codex', 1) }
        $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden -ArgumentList $fakeArguments `
            -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
        Start-Sleep -Milliseconds 500
        $appOut = Join-Path $work 'app.out'
        $arguments = @('--offscreen', '--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"")
        if ($plan.Flag) {
            $arguments += "`"--$($plan.Flag)-act=$($plan.Steps -join ',')`""
        } else {
            $env:NAVAK_TEST_RULES_ACT = ($plan.Steps -join ',')
        }
        $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -ArgumentList $arguments `
            -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
        $null = $app.Handle
        $deadline = (Get-Date).AddSeconds($Seconds)
        $done = "$($plan.Prefix) done"
        while (-not ((Test-Path $appOut) -and (Select-String -Path $appOut -Pattern $done -SimpleMatch -Quiet))) {
            if ((Get-Date) -gt $deadline) { Get-Content $appOut -Encoding UTF8 | Select-Object -Last 20; throw "the steps did not finish in $Seconds s" }
            if ($app.HasExited) { Get-Content $appOut -Encoding UTF8 | Select-Object -Last 20; throw "the window exited with $($app.ExitCode)" }
            Start-Sleep -Milliseconds 200
        }
        if (($Scene -in @('mcp-import', 'mcp-connections') -or $Scene -like 'browser-*') -and
            -not (Select-String -LiteralPath $appOut -Pattern "^$($plan.Prefix) failed=0$" -Quiet)) {
            Get-Content $appOut -Encoding UTF8 | Select-String -Pattern "^$($plan.Prefix) expect_failed"
            throw 'the panel checks failed before capture'
        }
        if ($Scene -eq 'browser-missing' -and -not (Select-String -LiteralPath $appOut -SimpleMatch -Quiet -Pattern 'BROWSER download=https://developer.microsoft.com/microsoft-edge/webview2/#download-section')) {
            throw 'the focused link did not request the official download page'
        }
        if ($Scene -eq 'browser-unreadable' -and -not (Select-String -LiteralPath $appOut -Pattern '^BROWSER retry$' -Quiet)) {
            throw 'the focused retry button did not start a runtime check'
        }
        Start-Sleep -Milliseconds 1500
        & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $shot
        Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -like "$($plan.Prefix)*" } | Select-Object -Last 3
    } finally {
        if ($Scene -like 'browser-*') { [Environment]::SetEnvironmentVariable('NAVAK_TEST_WEBVIEW_RUNTIME', $previousRuntime) }
        if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
        if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
        Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_TEST_WINDOW_SIZE, Env:NAVAK_TEST_RULES_ACT -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 300
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

$frontAfter = [NavakPanelsFront]::GetForegroundWindow()
if ($frontAfter -ne $frontBefore) {
    throw "the foreground window changed during the run: $frontBefore -> $frontAfter"
}
"shot $shot (front unchanged)"
