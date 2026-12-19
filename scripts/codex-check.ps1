# Shows the window's Codex scenes against the stand-in engine, from the
# keyboard, and optionally photographs each: the agent list of a new session
# (Ctrl+N; with -CodexMissing, Codex greyed as not found), the preset menu of
# a Codex session with full access armed for its second press, the header of
# a session in full access, and the notice of a session whose sandbox is not
# set up with its steps open. Fails (throws) when an expectation of the
# steps is missed.
#
#   pwsh -File scripts\codex-check.ps1 [-Scene agents|presets|full-access|sandbox] [-Theme dark|light]
#       [-Shot out.png] [-CodexMissing] [-TargetDir C:\Projects\navak\target] [-Profile release]
#
# Starts `examples/fake_engine.exe --codex 1` (three Codex sessions on top:
# `codex-auto`, `codex-full`, `codex-sandbox`), opens the window with
# `--palette-act` or `--act=pick-id:<id>` and `--switches-act`, no focus, no
# engine start; prints the window's PALETTE, SWITCH and ACT lines; stops both.
# With -Shot the steps stop on the scene and the window is photographed.
param(
    [ValidateSet('agents', 'presets', 'full-access', 'sandbox')]
    [string]$Scene = 'agents',
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [switch]$CodexMissing,
    [string]$Profile = 'release',
    [string]$TargetDir = '',
    [int]$Sessions = 40,
    [int]$Seconds = 180
)

# Each scene: the session it opens (or none), its steps and the prefix of the
# line that says they are done.
$scenes = @{
    'agents'      = @{
        Pick    = ''
        Prefix  = 'PALETTE'
        Palette = @(
            'until:palette=closed', 'key:ctrl-n', 'until:picker=new-session-agents', 'expect:new_session=agent',
            'wait:60', 'dump'
        )
        Switch  = @()
    }
    'presets'     = @{
        Pick    = 'codex-auto'
        Prefix  = 'SWITCH'
        Palette = @()
        Switch  = @(
            'until:agent=codex', 'expect:shown=3', 'focus', 'key:ctrl-shift-m', 'until:menu=mode',
            'expect:rows=read-only/auto*/full-access', 'row:full-access', 'key:enter', 'expect:armed=true', 'dump'
        )
    }
    'full-access' = @{
        Pick    = 'codex-full'
        Prefix  = 'SWITCH'
        Palette = @()
        Switch  = @('until:agent=codex', 'until:full_access=true', 'expect:mode=full-access', 'dump')
    }
    'sandbox'     = @{
        Pick    = 'codex-sandbox'
        Prefix  = 'PALETTE'
        # The steps open from the palette's command, as the link would.
        Palette = @(
            'until:palette=closed', 'wait:120', 'focus:field', 'key:ctrl-k', 'until:palette=open',
            'pick:feed::ToggleSandboxHelp', 'until:palette=closed', 'wait:30', 'dump'
        )
        Switch  = @('until:agent=codex', 'until:sandbox=true', 'dump')
    }
}
$plan = $scenes[$Scene]

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$exe = Join-Path $TargetDir "$Profile\navak-app.exe"
$fakeExe = Join-Path $TargetDir "$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-codex-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-codex-check-$PID"
$fake = $null
$app = $null
try {
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $fakeArguments = @($pipe, '--sessions', $Sessions, '--waiting', 3, '--working', 4, '--codex', 1)
    if ($CodexMissing) { $fakeArguments += @('--codex-missing', 1) }
    $fakeOut = Join-Path $work 'fake.out'
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $fakeArguments -RedirectStandardOutput $fakeOut
    Start-Sleep -Milliseconds 500
    $out = Join-Path $work 'app.out'
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme")
    if ($plan.Pick) { $arguments += "`"--act=pick-id:$($plan.Pick)`"" }
    $tail = @()
    if (-not $Shot) { $tail = @('quit') }
    if ($plan.Palette.Count -gt 0) {
        $steps = $plan.Palette
        if ($plan.Prefix -eq 'PALETTE') { $steps += $tail }
        $arguments += "`"--palette-act=$($steps -join ',')`""
    }
    if ($plan.Switch.Count -gt 0) {
        $steps = $plan.Switch
        if ($plan.Prefix -eq 'SWITCH') { $steps += $tail }
        $arguments += "`"--switches-act=$($steps -join ',')`""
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
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'PALETTE*' -or $_ -like 'SWITCH*' -or $_ -like 'ACT*' }
    foreach ($prefix in @('PALETTE', 'SWITCH')) {
        $failedLine = $lines | Where-Object { $_ -like "$prefix failed=*" } | Select-Object -Last 1
        if (-not $failedLine) { continue }
        $failed = [int]($failedLine -replace "^$prefix failed=", '')
        if ($failed -gt 0) { throw "$failed expectation(s) of the $prefix steps were not met" }
    }
    "CHECK ok scene=$Scene theme=$Theme shot=$Shot"
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
