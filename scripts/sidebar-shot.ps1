# Takes a picture of the main window with the session list in every state,
# against a stand-in engine, never the real one.
#
#   powershell -File scripts\sidebar-shot.ps1 [-Theme dark|light] [-Out .local\shots]
#       [-Name sidebar] [-Size 1440x900] [-Profile debug|release] [-Pick 'Ревью']
#       [-Expanded '1,3'] [-Sessions 40] [-Waiting 3] [-Working 3]
#
# The window opens off screen without focus (NAVAK_TEST_OFFSCREEN), selects
# the first session whose title holds -Pick (`--act=pick:…`) and the picture
# is taken once the window prints `ACT step=dump`. -Expanded writes the
# projects to open into the temporary profile before the start, as the list
# keeps them between runs. NAVAK_BIN_DIR points at a folder holding
# navak-app.exe and examples\fake_engine.exe when the build output is not
# under this checkout.
param(
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [string]$Out = '',
    [string]$Name = 'sidebar',
    [string]$Size = '1440x900',
    [ValidateSet('release', 'debug')][string]$Profile = 'debug',
    [string]$Pick = 'Ревью',
    [string]$Expanded = '',
    [int]$Sessions = 40,
    [int]$Waiting = 3,
    [int]$Working = 3,
    [int]$TimeoutSeconds = 120
)

$ErrorActionPreference = 'Stop'
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots' }
New-Item -ItemType Directory -Force $Out | Out-Null
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
$exe = Join-Path $binDir 'navak-app.exe'
$fakeExe = Join-Path $binDir 'examples\fake_engine.exe'
foreach ($path in @($exe, $fakeExe)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-sidebar-shot-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$pipe = "\\.\pipe\navak-sidebar-shot-$PID"
$appOut = Join-Path $work 'app.out'
$fake = $null
$app = $null

try {
    $env:NAVAK_PIPE = $pipe
    $env:NAVAK_HOME = Join-Path $work 'home'
    $env:NAVAK_TEST_WINDOW_SIZE = $Size
    if ($Expanded) {
        $folder = Join-Path $env:NAVAK_HOME 'data\window'
        New-Item -ItemType Directory -Force $folder | Out-Null
        $ids = ($Expanded -split ',' | ForEach-Object { [int]$_ }) -join ','
        [IO.File]::WriteAllText((Join-Path $folder 'sidebar.json'), "{`"expanded`":[$ids]}")
    }
    $fake = Start-Process -FilePath $fakeExe -PassThru -WindowStyle Hidden `
        -ArgumentList $pipe, '--sessions', $Sessions, '--waiting', $Waiting, '--working', $Working `
        -RedirectStandardOutput (Join-Path $work 'fake.out') -RedirectStandardError (Join-Path $work 'fake.err')
    Start-Sleep -Milliseconds 500
    $arguments = @('--no-focus', '--no-engine-start', "--theme=$Theme", "`"--act=pick:$Pick,dump`"")
    # Hidden: a debug build is a console program.
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden -ArgumentList $arguments `
        -RedirectStandardOutput $appOut -RedirectStandardError (Join-Path $work 'app.err')
    $null = $app.Handle
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ($true) {
        if ($app.HasExited) { throw "the window exited early (code $($app.ExitCode))" }
        if ((Test-Path $appOut) -and (@(Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match '^ACT step=dump' }).Count -ge 1)) { break }
        if ((Get-Date) -gt $deadline) { throw "no 'ACT step=dump' line in $TimeoutSeconds s" }
        Start-Sleep -Milliseconds 250
    }
    # Let a few frames draw the list.
    Start-Sleep -Seconds 2
    $file = Join-Path $Out "$Name-$Theme.png"
    & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $file
    Get-Content $appOut -Encoding UTF8 | Where-Object { $_ -match '^ACT' } | Select-Object -Last 6
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    if ($fake -and -not $fake.HasExited) { Stop-Process -Id $fake.Id -Confirm:$false }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME, Env:NAVAK_TEST_WINDOW_SIZE -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
