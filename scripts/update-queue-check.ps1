# What an update does to the queue, end to end with the real engine and the
# console client, without installing anything: two messages wait behind a
# running turn, `navak engine prepare-update` lets the turn end, saves
# everything and the engine exits; a new engine starts on the same data and
# the session and both messages are still there, nothing sent on its own;
# the next message then sends them in order, each exactly once.
#
#   pwsh -File scripts\update-queue-check.ps1 [-TargetDir C:\Projects\navak\target\engine16] [-Profile debug] [-NoBuild]
#
# Everything runs under NAVAK_HOME in a temporary folder, on a pipe of its
# own, with the stand-in agent (`navak-engine` example `fake_agent`) instead
# of `claude`: the owner's engine, sessions and subscription are not touched.
# Prints `CHECK ok …` or throws with the reason.
param(
    [string]$TargetDir = '',
    [string]$Profile = 'debug',
    [switch]$NoBuild,
    [int]$Seconds = 60
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }

if (-not $NoBuild) {
    $env:CARGO_TARGET_DIR = $TargetDir
    $buildArgs = @('build', '--locked', '-j', '2', '-p', 'navak-engine', '-p', 'navak-cli', '--bins', '--example', 'fake_agent')
    if ($Profile -eq 'release') { $buildArgs += '--release' }
    & cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
}
$bin = Join-Path $TargetDir $Profile
$navak = Join-Path $bin 'navak.exe'
$fakeSource = Join-Path $bin 'examples\fake_agent.exe'
foreach ($path in @($navak, (Join-Path $bin 'navak-engine.exe'), $fakeSource)) {
    if (-not (Test-Path $path)) { throw "build first: $path" }
}

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-update-queue-$PID"
$home_ = Join-Path $work 'home'
$history = Join-Path $work 'history'
$cwd = Join-Path $work 'work'
New-Item -ItemType Directory -Force $home_, $history, $cwd, (Join-Path $home_ 'config') | Out-Null
# A copy of its own: its log (`fake-claude.log`, `<pid> user <text>`) lists what reached the agent.
$fake = Join-Path $work 'fake-claude.exe'
Copy-Item $fakeSource $fake
$fakeLog = Join-Path $work 'fake-claude.log'
@"
schema_version = 5
[sessions]
idle_sleep_seconds = 600
[claude]
path = '$fake'
[history]
rescan_minutes = 0
projects_dir = '$history'
[notifications]
enabled = false
[tray]
enabled = false
[search]
enabled = false
"@ | Set-Content -Encoding utf8 (Join-Path $home_ 'config\config.toml')

$env:NAVAK_HOME = $home_
$env:NAVAK_PIPE = "\\.\pipe\navak-update-queue-$PID"
$enginePids = @()

function Invoke-Navak([string[]]$arguments) {
    $out = & $navak @arguments 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw "navak $($arguments -join ' ') failed ($LASTEXITCODE): $out" }
    $out
}

function Get-EnginePid {
    (Invoke-Navak @('engine', 'status', '--json') | ConvertFrom-Json).status.pid
}

function Get-Queue([string]$id) {
    @(Invoke-Navak @('queue', $id, '--json') | ConvertFrom-Json)
}

function Wait-Until([string]$what, [scriptblock]$test) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (-not (& $test)) {
        if ((Get-Date) -gt $deadline) { throw "timed out waiting for $what" }
        Start-Sleep -Milliseconds 200
    }
}

function Get-Delivered {
    if (-not (Test-Path $fakeLog)) { return @() }
    @(Get-Content $fakeLog -Encoding UTF8 | ForEach-Object { ($_ -split ' ', 2)[1] } | Where-Object { $_ -like 'user *' } | ForEach-Object { $_.Substring(5) })
}

function Get-Statuses([object[]]$queue) {
    ($queue | ForEach-Object { "$($_.id):$($_.status)" }) -join ' '
}

try {
    Invoke-Navak @('engine', 'start') | Out-Null
    $first = Get-EnginePid
    $enginePids += $first

    # The answer is the session, then its first queued message: the first id is the session's.
    $created = Invoke-Navak @('new', '--cwd', $cwd, '--no-follow', '--json', 'sleep:2 first')
    if ($created -notmatch '"id"\s*:\s*"([^"]+)"') { throw "no session id in: $created" }
    $id = $Matches[1]
    Wait-Until 'the first turn' { (Get-Queue $id | Where-Object { $_.status -eq 'sending' }).Count -eq 1 }
    $second = (Invoke-Navak @('send', $id, '--json', 'second') | ConvertFrom-Json).id
    $third = (Invoke-Navak @('send', $id, '--json', 'third') | ConvertFrom-Json).id
    $before = Get-Queue $id
    if ($before.Count -ne 3) { throw "expected 3 queue items before the update, got $($before.Count): $(Get-Statuses $before)" }

    $ready = Invoke-Navak @('engine', 'prepare-update', '--turn-wait', '20', '--json') | ConvertFrom-Json
    $stopped = @($ready.interrupted | Where-Object { $_ }).Count
    if ($stopped -gt 0) { throw "turns were stopped: $stopped" }
    Wait-Until 'the engine to exit' { -not (Get-Process -Id $first -ErrorAction SilentlyContinue) }
    Wait-Until 'the agent processes to end' { -not (Get-Process -Name 'fake-claude' -ErrorAction SilentlyContinue) }
    $log = Get-ChildItem (Join-Path $home_ 'data\logs') -File | Get-Content -Raw -Encoding UTF8 | Out-String
    if ($log -notmatch 'reason="update"') { throw 'the engine log does not say it stopped for an update' }

    # A new engine on the same data.
    Invoke-Navak @('engine', 'start') | Out-Null
    $next = Get-EnginePid
    $enginePids += $next
    if ($next -eq $first) { throw 'the same engine answered after prepare-update' }
    $after = Get-Queue $id
    Start-Sleep -Seconds 2
    $later = Get-Queue $id
    $expected = "$($before[0].id):done ${second}:queued ${third}:queued"
    if ((Get-Statuses $after) -ne $expected) { throw "queue after the restart: $(Get-Statuses $after), expected $expected" }
    if ((Get-Statuses $later) -ne $expected) { throw "the queue moved on its own after the restart: $(Get-Statuses $later)" }
    $delivered = Get-Delivered
    if (($delivered -join '|') -ne 'sleep:2 first') { throw "delivered before the next message: $($delivered -join ' | ')" }

    # The next message sends the rest in order, each once.
    Invoke-Navak @('send', $id, 'fourth') | Out-Null
    Wait-Until 'all four answered' { @(Get-Queue $id | Where-Object { $_.status -ne 'done' }).Count -eq 0 -and (Get-Queue $id).Count -eq 4 }
    $delivered = Get-Delivered
    if (($delivered -join '|') -ne 'sleep:2 first|second|third|fourth') { throw "delivered: $($delivered -join ' | ')" }

    "CHECK ok engines=$($enginePids.Count) queue_kept=2 delivered=4 doubled=0"
} finally {
    if (Test-Path $navak) { & $navak engine stop 2>&1 | Out-Null }
    foreach ($enginePid in @($enginePids | Where-Object { $_ })) { Stop-Process -Id $enginePid -Force -ErrorAction SilentlyContinue }
    Remove-Item Env:NAVAK_PIPE, Env:NAVAK_HOME -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
