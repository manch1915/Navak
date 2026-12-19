# Runs the panel's keyboard commands against a stand-in engine and reports
# where the selection landed, optionally photographing the window after.
#
#   powershell -File scripts\sidebar-select.ps1 -Steps last,first [-Group project] [-Shot out.png]
#
# Starts `examples/fake_engine.exe` with -Sessions sessions on a private pipe,
# opens the window with `--select=<steps>` (no focus, no engine start), prints
# its SELECT lines, takes the picture once all steps ran, and stops both.
param(
    [Parameter(Mandatory)][string]$Steps,
    [ValidateSet('state', 'project')][string]$Group = 'state',
    [int]$Sessions = 5000,
    [int]$Waiting = 12,
    [string]$Theme = 'dark',
    [string]$Shot = '',
    [string]$Profile = 'release'
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\$Profile\navak-app.exe"
$fakeExe = Join-Path $root "target\$Profile\examples\fake_engine.exe"
foreach ($path in @($exe, $fakeExe)) { if (-not (Test-Path $path)) { throw "build first: $path" } }

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-sidebar-select-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-sidebar-select-$PID"
$fake = $null
$app = $null
try {
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $pipe, '--sessions', $Sessions, '--waiting', $Waiting, '--working', 10 `
        -RedirectStandardOutput (Join-Path $work 'fake.out')
    Start-Sleep -Milliseconds 500
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $out = Join-Path $work 'app.out'
    $app = Start-Process -FilePath $exe -PassThru -RedirectStandardOutput $out `
        -ArgumentList '--no-focus', '--no-engine-start', "--theme=$Theme", "--group=$Group", "--select=$Steps"
    $deadline = (Get-Date).AddSeconds(90)
    while (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern 'SELECT done' -Quiet))) {
        if ((Get-Date) -gt $deadline) { throw 'the steps did not finish in 90 s' }
        if ($app.HasExited) { throw "the window exited with $($app.ExitCode)" }
        Start-Sleep -Milliseconds 200
    }
    Get-Content $out | Where-Object { $_ -like 'SELECT*' }
    if ($Shot) { & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $Shot }
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
