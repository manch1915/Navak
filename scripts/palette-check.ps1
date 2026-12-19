# Drives the command palette, the keys screen and the window's focus ring
# against a stand-in engine, keys only: a command chosen in the palette runs
# with focus in the session panel, in the feed and in the message field and
# focus comes back where it was; `Esc` gives focus back; `Ctrl+/` shows the
# keys screen; `F6` and `Shift+F6` go round the window (panel, feed, field,
# right-hand panel when open, status bar) and come back. Fails (throws) when
# an expectation of the steps is missed or the engine saw other actions than
# the steps make. With -Shot photographs the open palette, and the keys
# screen into the same name with `-keys` before the extension.
#
#   pwsh -File scripts\palette-check.ps1 [-Theme dark|light] [-Shot out.png]
#       [-TargetDir C:\Projects\navak\target\win-queue] [-Profile release]
#
# Starts `examples/fake_engine.exe` on a pipe of its own with NAVAK_HOME in a
# temporary folder (the palette writes its usage file there), opens the
# window with `--act=pick:<Pick>` and `--palette-act=<Steps>`, no focus, no
# engine start; prints the window's PALETTE lines; stops both.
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

$run = @(
    'until:palette=closed', 'dump',
    # From the session panel: grouping by project. The panel's commands bring
    # focus into the panel, as their keys do (Ctrl+Alt+G, Ctrl+Alt+P).
    'focus:panel', 'expect:focus=panel',
    'key:ctrl-k', 'until:palette=open', 'expect:focus=palette',
    'type:груп', 'wait:10', 'pick:sidebar::ToggleGrouping',
    'until:grouping=project', 'expect:palette=closed', 'expect:focus=panel', 'expect:last=sidebar::togglegrouping',
    # From the feed: back to grouping by state; a feed command keeps focus there.
    'focus:feed', 'expect:focus=feed',
    'key:ctrl-k', 'until:palette=open', 'type:группир', 'wait:10', 'pick:sidebar::ToggleGrouping',
    'until:grouping=state', 'expect:focus=panel',
    'focus:feed', 'key:ctrl-k', 'until:palette=open', 'type:к началу', 'wait:10', 'pick:feed::FeedTop',
    'until:palette=closed', 'expect:focus=feed', 'expect:last=feed::feedtop',
    # From the message field: pin the open session; a field command keeps focus there.
    # The stand-in's session under -Pick starts pinned.
    'focus:field', 'expect:focus=field', 'expect:pinned=true',
    'key:ctrl-shift-p', 'until:palette=open', 'type:закреп', 'wait:10', 'pick:sidebar::TogglePin',
    'until:pinned=false', 'expect:focus=panel',
    'focus:field', 'key:ctrl-k', 'until:palette=open', 'type:во время хода', 'wait:10', 'pick:queue::ToggleEnterDuringTurn',
    'until:palette=closed', 'expect:focus=field', 'expect:last=queue::toggleenterduringturn',
    # Esc: the first clears the query, the second closes and gives focus back.
    'key:ctrl-k', 'until:palette=open', 'type:xyz', 'wait:10', 'expect:hits=0',
    'key:escape', 'expect:palette=open', 'expect:query_len=0',
    'key:escape', 'until:palette=closed', 'expect:focus=field',
    'focus:feed', 'key:ctrl-k', 'until:palette=open', 'key:escape', 'until:palette=closed', 'expect:focus=feed',
    'focus:panel', 'key:ctrl-k', 'until:palette=open', 'key:ctrl-k', 'until:palette=closed', 'expect:focus=panel',
    # A session from the palette.
    'focus:field', 'key:ctrl-k', 'until:palette=open', "type:@$Pick", 'wait:10', "session:$Pick",
    'until:palette=closed', 'expect:focus=field',
    # The keys screen, from the field and back.
    'key:ctrl-/', 'until:keys=open', 'expect:focus=keys', 'key:down', 'key:down',
    'key:escape', 'until:keys=closed', 'expect:focus=field',
    # The ring of F6 without the right-hand panel, and back with Shift+F6.
    'focus:panel', 'key:f6', 'expect:focus=feed', 'key:f6', 'expect:focus=field',
    'key:f6', 'expect:focus=status', 'key:f6', 'expect:focus=panel',
    'key:shift-f6', 'expect:focus=status', 'key:shift-f6', 'expect:focus=field',
    'key:shift-f6', 'expect:focus=feed', 'key:shift-f6', 'expect:focus=panel',
    # With the right-hand panel open it is a stop of its own.
    'key:ctrl-alt-b', 'until:side=open', 'expect:focus=side',
    'focus:field', 'key:f6', 'expect:focus=side', 'key:f6', 'expect:focus=status',
    'key:f6', 'expect:focus=panel', 'key:shift-f6', 'expect:focus=status', 'key:shift-f6', 'expect:focus=side',
    # A palette command for the panel's row, then the panel closes from the palette.
    'key:ctrl-k', 'until:palette=open', 'type:правую', 'wait:10', 'pick:side_panel::TogglePanel',
    'until:side=closed',
    'dump', 'quit'
)
$shotSteps = @(
    'until:palette=closed', 'focus:field',
    'key:ctrl-k', 'until:palette=open', 'type:се', 'wait:20', 'dump', 'wait:240',
    'key:escape', 'key:escape', 'until:palette=closed',
    'key:ctrl-/', 'until:keys=open', 'dump', 'wait:240',
    'quit'
)
if (-not $Steps) {
    if ($Shot) { $Steps = ($shotSteps -join ',') } else { $Steps = ($run -join ',') }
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

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-palette-check-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-palette-check-$PID"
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
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick`"", "`"--palette-act=$Steps`"")
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out -ArgumentList $arguments
    $deadline = (Get-Date).AddSeconds($Seconds)
    $shots = @()
    if ($Shot) {
        $keysShot = [IO.Path]::ChangeExtension($Shot, $null).TrimEnd('.') + '-keys' + [IO.Path]::GetExtension($Shot)
        $shots = @($Shot, $keysShot)
    }
    $taken = 0
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'PALETTE done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { Get-Content $out -Encoding UTF8; throw "the steps did not finish in $Seconds s" }
        if ($app.HasExited) { Get-Content $out -Encoding UTF8; throw "the window exited with $($app.ExitCode)" }
        if ($taken -lt $shots.Count -and (Test-Path $out)) {
            $dumps = @(Select-String -Path $out -Pattern 'PALETTE step=Dump' -Encoding UTF8).Count
            if ($dumps -gt $taken) {
                Start-Sleep -Milliseconds 1000
                & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $shots[$taken]
                $taken += 1
            }
        }
        Start-Sleep -Milliseconds 200
    }
    $lines = Get-Content $out -Encoding UTF8
    $lines | Where-Object { $_ -like 'PALETTE*' }
    $failedLine = $lines | Where-Object { $_ -like 'PALETTE failed=*' } | Select-Object -Last 1
    if (-not $failedLine) { throw 'the check printed no PALETTE failed= line' }
    $failed = [int]($failedLine -replace '^PALETTE failed=', '')
    if ($failed -gt 0) { throw "$failed expectation(s) of the steps were not met" }
    if ($Shot) {
        if ($taken -lt $shots.Count) { throw "took $taken of $($shots.Count) pictures" }
        "CHECK ok shots=$($shots -join ';')"
    } else {
        $usageFound = @(Get-ChildItem -Path $env:NAVAK_HOME -Recurse -Filter 'palette.json' -ErrorAction SilentlyContinue).Count
        if ($usageFound -lt 1) { throw "the palette wrote no usage file under $($env:NAVAK_HOME)" }
        $handler = ($lines | Where-Object { $_ -like 'PALETTE step=Dump*' } | Select-Object -Last 1) -replace '.*handler_max_us=(\d+).*', '$1'
        "CHECK ok handler_max_us=$handler"
    }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
