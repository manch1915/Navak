# Installer smoke test: silent install of version 1, the engine from the
# installed copy, update to version 2 from a local package while the engine
# runs, silent uninstall, and what is left afterwards; then a second install
# over the kept data and a second uninstall.
#
# Defaults it checks: after install, autostart is registered by the install
# hook and the engine shows its tray icon; autostart and the icon the user
# turned off before the update stay off after it; uninstall removes autostart
# and keeps the engine home (database, history, settings) and the data folders.
#
# With -SignTool and -UpdateKey (builds made with `dist.ps1 -UpdateTestKey`)
# the update goes the window's way: a local HTTP server offers version 2 in a
# `latest.json` signed with the test key, `navak-app --update-act=check,apply`
# checks, downloads, verifies and starts `Update.exe` itself, and the window
# Velopack starts afterwards reports with `--update-act=after,quit` whether the
# new engine came up. Without them `Update.exe apply` is called directly. Every check prints one
# line `PASS|FAIL|INFO <what>: <fact>`; a table of all of them closes the run.
#
# Meant for a throwaway CI machine (it installs, writes the user's PATH and Run
# key, and uninstalls), never for a developer's own profile.
#
#   pwsh -File scripts/installer-smoke.ps1 -SetupV1 rel1/Navak.Desktop-win-Setup.exe `
#        -PackageV2 rel2/Navak.Desktop-0.1.1-full.nupkg -V1 0.1.0 -V2 0.1.1 -WorkDir smoke -ReleasesDir rel2
#
# With -InstallOnly (the release workflow) there is no version 2: install,
# start and stop the engine, uninstall. -PackageV2 and -V2 are then not needed.
#
#   pwsh -File scripts/installer-smoke.ps1 -InstallOnly -SetupV1 releases/Navak.Desktop-win-Setup.exe `
#        -V1 0.1.0 -WorkDir smoke
#
# Exit code 0 only when every check passes.

[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$SetupV1,
    [string]$PackageV2 = '',
    [Parameter(Mandatory)] [string]$V1,
    [string]$V2 = '',
    [Parameter(Mandatory)] [string]$WorkDir,
    # Only install, engine start and stop, uninstall: no update step.
    [switch]$InstallOnly,
    [string]$PackId = 'Navak.Desktop',
    # Release folder of version 2, whose files (delta package, feed, portable zip) are reported with sizes.
    # One folder rather than a list: pwsh -File splits an array argument into positional ones.
    [string]$ReleasesDir = '',
    # `update_test_sign.exe` (navak-update example) and the test key it made.
    [string]$SignTool = '',
    [string]$UpdateKey = ''
)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
Set-StrictMode -Version Latest
$here = $PSScriptRoot

$SetupV1 = (Resolve-Path $SetupV1).Path
if (-not $InstallOnly) {
    if (-not $PackageV2 -or -not $V2) { throw 'installer-smoke: -PackageV2 and -V2 are needed unless -InstallOnly' }
    $PackageV2 = (Resolve-Path $PackageV2).Path
}
New-Item -ItemType Directory -Force $WorkDir | Out-Null
$WorkDir = (Resolve-Path $WorkDir).Path
$installRoot = Join-Path $env:LOCALAPPDATA $PackId
$bin = Join-Path $installRoot 'current'
$updater = Join-Path $installRoot 'Update.exe'
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$PackId"
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$aumidKey = 'HKCU:\Software\Classes\AppUserModelId\Navak.Engine'
$hookLog = Join-Path $WorkDir 'hooks.log'

# The engine and the hooks of this run use a home and a pipe of their own.
$env:NAVAK_HOME = Join-Path $WorkDir 'home'
$env:NAVAK_PIPE = "\\.\pipe\navak-smoke-$PID"
$env:NAVAK_HOOK_LOG = $hookLog
New-Item -ItemType Directory -Force $env:NAVAK_HOME | Out-Null

$results = [System.Collections.Generic.List[object]]::new()
function Check([string]$stage, [string]$what, [bool]$ok, [string]$fact) {
    $verdict = if ($ok) { 'PASS' } else { 'FAIL' }
    $results.Add([pscustomobject]@{ Stage = $stage; Result = $verdict; Check = $what; Fact = $fact })
    $color = if ($ok) { 'Green' } else { 'Red' }
    Write-Host "$verdict [$stage] ${what}: $fact" -ForegroundColor $color
}
function Check-Payload([string]$stage) {
    try {
        $count = & (Join-Path $PSScriptRoot 'check-dist-files.ps1') -Directory $bin -Installed
        Check $stage 'installed files match SHA256SUMS' $true "$count files"
    } catch {
        Check $stage 'installed files match SHA256SUMS' $false $_.Exception.Message
    }
}
function Info([string]$stage, [string]$what, [string]$fact) {
    $results.Add([pscustomobject]@{ Stage = $stage; Result = 'INFO'; Check = $what; Fact = $fact })
    Write-Host "INFO [$stage] ${what}: $fact"
}
function Section([string]$title) { Write-Host "`n===== $title =====" -ForegroundColor Cyan }

# Runs a program, prints its output, returns @{ Code; Out; Ms }.
function Invoke-Logged([string]$exe, [string[]]$arguments, [int]$timeoutSec = 180) {
    Write-Host "> $exe $($arguments -join ' ')"
    $out = Join-Path $WorkDir ("run-{0}.out" -f [guid]::NewGuid().ToString('N'))
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # Start-Process joins the arguments with spaces: quote the ones that contain any.
    $quoted = @($arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } })
    $p = Start-Process -FilePath $exe -ArgumentList $quoted -PassThru -NoNewWindow `
        -RedirectStandardOutput $out -RedirectStandardError "$out.err"
    $null = $p.Handle
    if (-not $p.WaitForExit($timeoutSec * 1000)) {
        $p.Kill()
        Write-Host "  (killed after $timeoutSec s)"
    }
    $p.WaitForExit()
    $sw.Stop()
    $text = ((Get-Content $out -Raw -ErrorAction SilentlyContinue) + (Get-Content "$out.err" -Raw -ErrorAction SilentlyContinue))
    if ($null -eq $text) { $text = '' }
    $text = $text.Trim()
    if ($text) { $text -split "`r?`n" | ForEach-Object { Write-Host "  | $_" } }
    Write-Host "  exit $($p.ExitCode), $($sw.ElapsedMilliseconds) ms"
    @{ Code = $p.ExitCode; Out = $text; Ms = $sw.ElapsedMilliseconds }
}

function Get-UserPath {
    (Get-Item 'HKCU:\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames')
}
function Test-PathEntry([string]$dir) {
    $want = $dir.TrimEnd('\').ToLowerInvariant()
    @((Get-UserPath) -split ';' | Where-Object { $_.Trim().TrimEnd('\').ToLowerInvariant() -eq $want }).Count -gt 0
}
function Get-RunValue {
    $key = Get-Item -LiteralPath $runKey -ErrorAction SilentlyContinue
    if ($key) { $key.GetValue('Navak', $null) } else { $null }
}
function Get-Shortcuts {
    $shell = New-Object -ComObject WScript.Shell
    $places = @([Environment]::GetFolderPath('StartMenu'), [Environment]::GetFolderPath('Desktop'))
    foreach ($place in $places) {
        Get-ChildItem -LiteralPath $place -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ForEach-Object {
            $target = $shell.CreateShortcut($_.FullName).TargetPath
            if ($target -like "$installRoot*") { "$($_.FullName) -> $target" }
        }
    }
}
function Get-EnginePid {
    $r = Invoke-Logged (Join-Path $bin 'navak.exe') @('--no-autostart', 'engine', 'status', '--json') 30
    if ($r.Code -ne 0) { return $null }
    # `engine status --json` nests the engine's own pid under `status`.
    try { ($r.Out | ConvertFrom-Json).status.pid } catch { $null }
}
function Test-ProcessAlive([int]$id) { $null -ne (Get-Process -Id $id -ErrorAction SilentlyContinue) }
# The engine's tray icon lives on a hidden top-level window of this class
# (`navak_engine::TRAY_WINDOW_CLASS`); the engine creates it only with `tray.enabled` on.
$trayClass = 'tray_icon_app'
Add-Type -Namespace NavakSmoke -Name Win -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
[DllImport("user32.dll")]
public static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
'@
function Test-TrayWindow([int]$enginePid, [int]$waitSec = 15) {
    $deadline = (Get-Date).AddSeconds($waitSec)
    do {
        $after = [IntPtr]::Zero
        while ($true) {
            $after = [NavakSmoke.Win]::FindWindowExW([IntPtr]::Zero, $after, $trayClass, $null)
            if ($after -eq [IntPtr]::Zero) { break }
            $owner = 0
            $null = [NavakSmoke.Win]::GetWindowThreadProcessId($after, [ref]$owner)
            if ($owner -eq $enginePid) { return $true }
        }
        Start-Sleep -Milliseconds 300
    } while ((Get-Date) -lt $deadline)
    $false
}
# The user's autostart choice, kept in the settings folder (`navak_win::autostart::CHOICE_FILE`).
$choiceFile = Join-Path $env:NAVAK_HOME 'config\autostart-choice'
function Get-Choice { if (Test-Path $choiceFile) { (Get-Content $choiceFile -Raw).Trim() } else { '' } }
# Names of the files under the engine's home (database, history, settings), relative.
function Get-HomeFiles {
    @(Get-ChildItem -LiteralPath $env:NAVAK_HOME -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\logs\\' } |
        ForEach-Object { $_.FullName.Substring($env:NAVAK_HOME.Length) } | Sort-Object)
}
function Show-HookLog([string]$stage) {
    $text = if (Test-Path $hookLog) { Get-Content $hookLog -Raw } else { '' }
    Write-Host "--- hook log after $stage ---"
    Write-Host $text
    $text
}

# ---------------------------------------------------------------------------
Section 'environment'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$elevated = ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
Info 'env' 'runner' ("{0}, user {1}, elevated session {2}" -f [Environment]::OSVersion.VersionString, $identity.Name, $elevated)
Info 'env' 'install root' $installRoot

# The user's data, which no step may touch.
$markers = @(
    (Join-Path $env:LOCALAPPDATA 'Navak\smoke-user-data.txt'),
    (Join-Path $env:APPDATA 'Navak\smoke-user-settings.txt')
)
foreach ($m in $markers) {
    New-Item -ItemType Directory -Force (Split-Path $m) | Out-Null
    Set-Content -LiteralPath $m -Value "kept $(Get-Date -Format o)"
}
Check 'env' 'nothing installed yet' (-not (Test-Path $installRoot)) "Test-Path $installRoot"
& (Join-Path $here 'install-diff.ps1') -Snapshot (Join-Path $WorkDir 'before.json')
if ($LASTEXITCODE) { throw 'Could not capture the pre-install snapshot' }

# Setup.exe asks for no elevation in its manifest: read it with mt.exe from the SDK.
$mt = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin' -Recurse -Filter mt.exe -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
if ($mt) {
    $manifest = Join-Path $WorkDir 'setup.manifest'
    & $mt.FullName -nologo "-inputresource:$SetupV1;#1" "-out:$manifest" | Out-Null
    $level = if (Test-Path $manifest) {
        ([regex]::Match((Get-Content $manifest -Raw), 'requestedExecutionLevel[^>]*level="([^"]+)"')).Groups[1].Value
    } else { '' }
    if ($level) {
        Check 'install' 'Setup.exe requests no elevation' ($level -eq 'asInvoker') "requestedExecutionLevel=$level"
    } else {
        Info 'install' 'Setup.exe manifest' "no requestedExecutionLevel found (mt.exe exit $LASTEXITCODE)"
    }
} else {
    Info 'install' 'Setup.exe manifest' 'mt.exe not found, level not read'
}
Info 'install' 'Setup.exe size' ('{0:N0} bytes ({1:N2} MB)' -f (Get-Item $SetupV1).Length, ((Get-Item $SetupV1).Length / 1MB))
if (-not $InstallOnly) {
    Info 'update' 'full package v2 size' ('{0:N0} bytes ({1:N2} MB)' -f (Get-Item $PackageV2).Length, ((Get-Item $PackageV2).Length / 1MB))
}
if ($ReleasesDir -and (Test-Path $ReleasesDir)) {
    foreach ($f in Get-ChildItem -LiteralPath $ReleasesDir -File | Sort-Object Name) {
        Info 'update' "size of $($f.Name)" ('{0:N0} bytes ({1:N2} MB)' -f $f.Length, ($f.Length / 1MB))
    }
}

# ---------------------------------------------------------------------------
Section "install $V1"
$r = Invoke-Logged $SetupV1 @('--silent', '--verbose', '--log', (Join-Path $WorkDir 'setup.log')) 300
Check 'install' 'Setup.exe --silent exit code' ($r.Code -eq 0) "exit $($r.Code) in $($r.Ms) ms"
Check 'install' 'installed into the user profile' (Test-Path (Join-Path $bin 'navak-app.exe')) $installRoot
foreach ($exe in 'navak.exe', 'navak-engine.exe', 'navak-app.exe') {
    Check 'install' "$exe in current" (Test-Path (Join-Path $bin $exe)) (Join-Path $bin $exe)
}
Check-Payload 'install'
if (Test-Path $installRoot) {
    $tree = Get-ChildItem -LiteralPath $installRoot -Recurse -Force | ForEach-Object {
        '{0} {1:N0}' -f $_.FullName.Substring($installRoot.Length), $(if ($_.PSIsContainer) { 0 } else { $_.Length })
    }
    Info 'install' 'install folder' ("`n    " + ($tree -join "`n    "))
}
$entry = Get-ItemProperty -LiteralPath $uninstallKey -ErrorAction SilentlyContinue
Check 'install' 'Apps & features entry (HKCU Uninstall key)' ($null -ne $entry) $uninstallKey
if ($entry) {
    Info 'install' 'uninstall entry' ("DisplayName={0}; DisplayVersion={1}; Publisher={2}; InstallLocation={3}; QuietUninstallString={4}; EstimatedSize={5} KB" -f `
        $entry.DisplayName, $entry.DisplayVersion, $entry.Publisher, $entry.InstallLocation, $entry.QuietUninstallString, $entry.EstimatedSize)
    Check 'install' 'entry shows version 1' ($entry.DisplayVersion -eq $V1) "DisplayVersion=$($entry.DisplayVersion)"
}
$machineEntry = Test-Path "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$PackId"
Check 'install' 'nothing written for all users (HKLM)' (-not $machineEntry) "HKLM Uninstall\$PackId exists: $machineEntry"
$links = @(Get-Shortcuts)
Check 'install' 'shortcut into the install folder' ($links.Count -gt 0) ($(if ($links) { $links -join '; ' } else { 'none' }))
Check 'install' 'navak.exe folder on the user PATH' (Test-PathEntry $bin) "HKCU\Environment\Path=$(Get-UserPath)"
$machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$env:Path = "$machinePath;$([Environment]::GetEnvironmentVariable('Path', 'User'))"
$found = (& where.exe navak 2>$null | Select-Object -First 1)
Check 'install' 'a new shell finds navak' ($found -eq (Join-Path $bin 'navak.exe')) "where navak -> $found"
$hooks = Show-HookLog 'install'
Check 'install' 'install hook ran in the installed layout' ($hooks -match 'Install \S*: .*installed layout: true') 'hooks.log'
Check 'install' 'install hook steps ok' ($hooks -match 'ok   add .* to the user PATH' -and $hooks -cnotmatch ' FAIL ') 'hooks.log'
# On by default: the install hook registers the engine itself, nobody ran `autostart on`.
Check 'install' 'install hook turned autostart on' ($hooks -match 'ok   autostart on unless the user turned it off .*registered') 'hooks.log'
$run = Get-RunValue
Check 'install' 'autostart registered after install, into the install folder' ($run -like "*$bin\navak-engine.exe*--detach*") "Run\Navak=$run"
Check 'install' 'no autostart choice recorded by the install' ((Get-Choice) -eq '') "choice '$(Get-Choice)'"
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('--version') 30
Check 'install' 'navak --version' ($r.Out -eq "navak $V1") $r.Out

# ---------------------------------------------------------------------------
Section 'engine from the installed copy (version 1)'
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('paths') 30
Check 'engine1' 'navak paths uses NAVAK_HOME' ($r.Code -eq 0 -and $r.Out -like "*$($env:NAVAK_HOME)*") 'see output above'
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'start') 60
Check 'engine1' 'navak engine start' ($r.Code -eq 0) $r.Out
$enginePid = Get-EnginePid
Check 'engine1' 'engine answers engine status' ($null -ne $enginePid) "pid $enginePid"
if ($enginePid) {
    $path = (Get-Process -Id $enginePid -ErrorAction SilentlyContinue).Path
    Check 'engine1' 'engine runs from the install folder' ($path -like "$bin*") $path
}
if ($enginePid) {
    # No config.toml in this home yet: the tray icon is on by default.
    Check 'engine1' 'tray icon on by default (engine owns its tray window)' (Test-TrayWindow $enginePid) "class $trayClass, pid $enginePid"
}
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'autostart', 'status') 30
Check 'engine1' 'navak engine autostart status says on' ($r.Out -like 'autostart on:*') $r.Out

# ---------------------------------------------------------------------------
if ($InstallOnly) {
    Section 'engine stop (no update in this run)'
    $r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'stop') 60
    Check 'engine1' 'navak engine stop' ($r.Code -eq 0) $r.Out
    if ($enginePid) {
        $deadline = (Get-Date).AddSeconds(30)
        while ((Test-ProcessAlive $enginePid) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300 }
        Check 'engine1' 'engine process exited' (-not (Test-ProcessAlive $enginePid)) "pid $enginePid alive: $(Test-ProcessAlive $enginePid)"
    }
    # Uninstall below then runs with the engine running, as in the full run.
    $r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'start') 60
    Check 'engine1' 'navak engine start again' ($r.Code -eq 0) $r.Out
    $enginePid = Get-EnginePid
    Check 'engine1' 'engine answers engine status again' ($null -ne $enginePid) "pid $enginePid"
} else {
# The update and version 2's engine; not indented, to keep the history readable.
Section 'the user turns autostart and the tray icon off before the update'
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'autostart', 'off') 30
Check 'choice' 'navak engine autostart off' ($r.Code -eq 0) $r.Out
Check 'choice' 'autostart entry gone' (-not (Get-RunValue)) "Run\Navak=$(Get-RunValue)"
Check 'choice' 'the choice is recorded in the settings folder' ((Get-Choice) -eq 'off') "choice '$(Get-Choice)'"
# The tray icon's switch is `tray.enabled` in config.toml; both update paths below write it off.
$trayOff = "[tray]`nenabled = false`n"
Section "update to $V2 while the engine runs"
$packages = Join-Path $installRoot 'packages'
$packagesBefore = @(Get-ChildItem -LiteralPath $packages -Filter '*-full.nupkg' -ErrorAction SilentlyContinue | ForEach-Object Name)
Info 'update' 'full packages Velopack keeps before the update' ($packagesBefore -join ', ')
if ($SignTool -and $UpdateKey) {
    # --- the window's way ---------------------------------------------------
    $feed = Join-Path $WorkDir 'feed'
    New-Item -ItemType Directory -Force $feed | Out-Null
    $packageName = Split-Path -Leaf $PackageV2
    Copy-Item -LiteralPath $PackageV2 -Destination (Join-Path $feed $packageName) -Force
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start(); $port = $listener.LocalEndpoint.Port; $listener.Stop()
    $base = "http://127.0.0.1:$port"
    $now = [DateTime]::UtcNow
    $manifestJson = [ordered]@{
        format   = 1
        version  = $V2
        channel  = 'stable'
        pub_date = $now.AddHours(-1).ToString("yyyy-MM-ddTHH:mm:ssZ")
        expires  = $now.AddDays(7).ToString("yyyy-MM-ddTHH:mm:ssZ")
        package  = [ordered]@{
            url    = "$base/$packageName"
            name   = $packageName
            size   = (Get-Item $PackageV2).Length
            sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $PackageV2).Hash.ToLowerInvariant()
        }
    } | ConvertTo-Json -Depth 4 -Compress
    $manifestPath = Join-Path $feed 'latest.json'
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))
    $r = Invoke-Logged $SignTool @('sign', $UpdateKey, $manifestPath) 30
    Check 'update' 'manifest signed with the test key' ($r.Code -eq 0 -and (Test-Path "$manifestPath.minisig")) "exit $($r.Code)"
    $server = Start-Process -FilePath 'python' -ArgumentList @('-m', 'http.server', $port, '--bind', '127.0.0.1', '--directory', $feed) `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $WorkDir 'http.out') -RedirectStandardError (Join-Path $WorkDir 'http.log')
    $deadline = (Get-Date).AddSeconds(20)
    do {
        Start-Sleep -Milliseconds 300
        $up = try { (Invoke-WebRequest "$base/latest.json" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200 } catch { $false }
    } while (-not $up -and (Get-Date) -lt $deadline)
    Check 'update' 'local update server answers' $up "$base/latest.json"
    $configDir = Join-Path $env:NAVAK_HOME 'config'
    New-Item -ItemType Directory -Force $configDir | Out-Null
    Set-Content -LiteralPath (Join-Path $configDir 'config.toml') -Encoding utf8 -Value @"
schema_version = 5
[update]
manifest_url = "$base/latest.json"
check_hours = 0
[search]
enabled = false
$trayOff
"@
    $actLog = Join-Path $WorkDir 'update-act.log'
    $env:NAVAK_UPDATE_ACT_LOG = $actLog
    $updatesDir = Join-Path $env:NAVAK_HOME 'data\updates'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $window = Start-Process -FilePath (Join-Path $bin 'navak-app.exe') -ArgumentList @('--update-act=check,apply', '--no-focus') -PassThru `
        -RedirectStandardOutput (Join-Path $WorkDir 'window-v1.out') -RedirectStandardError (Join-Path $WorkDir 'window-v1.err')
    $null = $window.Handle
    $exited = $window.WaitForExit(240000)
    Check 'update' 'window of version 1 checked, applied and left' ($exited -and $window.ExitCode -eq 0) "exited $exited, code $(if ($exited) { $window.ExitCode }), $($sw.ElapsedMilliseconds) ms"
    if (-not $exited) { $window.Kill() }
    $deadline = (Get-Date).AddSeconds(240)
    do {
        $act = if (Test-Path $actLog) { Get-Content $actLog -Raw } else { '' }
        if ($act -match 'UPDATE after ') { break }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    Write-Host "--- window update log ---"; Write-Host $act
    Check 'update' 'window found version 2 and verified it' ($act -match "UPDATE checked ready $([regex]::Escape($V2))") 'update-act.log'
    $census = [regex]::Match($act, 'UPDATE census (.*)').Groups[1].Value
    Check 'update' 'window asked the engine what the update interrupts' ($census -ne '') "census $census"
    Check 'update' 'window started Update.exe' ($act -match "UPDATE applying $([regex]::Escape($V2))") 'update-act.log'
    Check 'update' 'window of version 2 came back and saw its engine' ($act -match "UPDATE after updated $([regex]::Escape($V2))") "$([regex]::Match($act, 'UPDATE after .*').Value) after $($sw.ElapsedMilliseconds) ms"
    Check 'update' 'marker of the update removed' (-not (Test-Path (Join-Path $updatesDir 'applying.json'))) $updatesDir
    $applyLog = Join-Path $updatesDir 'update-apply.log'
    if (Test-Path $applyLog) { Copy-Item $applyLog (Join-Path $WorkDir 'update.log') -Force }
    Check 'update' 'Update.exe wrote its log where the window names it' (Test-Path $applyLog) 'data\updates\update-apply.log'
    $packagesAfter = @(Get-ChildItem -LiteralPath $packages -Filter '*-full.nupkg' -ErrorAction SilentlyContinue | ForEach-Object Name)
    Info 'update' 'full packages Velopack keeps after the update (what a rollback could use)' ($packagesAfter -join ', ')
    # The window of version 2 ends itself (`quit`); one still open is closed here.
    Get-Process -Name 'navak-app' -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$bin*" } | ForEach-Object {
        Info 'update' 'window still open after its steps' "pid $($_.Id), closed"
        Stop-Process -Id $_.Id -Force
    }
    Remove-Item Env:NAVAK_UPDATE_ACT_LOG -ErrorAction SilentlyContinue
    if ($server -and -not $server.HasExited) { Stop-Process -Id $server.Id -Force }
} else {
    # --- Update.exe directly ------------------------------------------------
    $configDir = Join-Path $env:NAVAK_HOME 'config'
    New-Item -ItemType Directory -Force $configDir | Out-Null
    Set-Content -LiteralPath (Join-Path $configDir 'config.toml') -Encoding utf8 -Value "schema_version = 5`n[search]`nenabled = false`n$trayOff"
    New-Item -ItemType Directory -Force $packages | Out-Null
    $staged = Join-Path $packages (Split-Path -Leaf $PackageV2)
    Copy-Item -LiteralPath $PackageV2 -Destination $staged -Force
    $r = Invoke-Logged $updater @('--silent', '--verbose', '--log', (Join-Path $WorkDir 'update.log'), 'apply', '--norestart', '--package', $staged) 300
    Check 'update' 'Update.exe apply exit code' ($r.Code -eq 0) "exit $($r.Code) in $($r.Ms) ms"
}
$deadline = (Get-Date).AddSeconds(60)
do {
    $version = if (Test-Path (Join-Path $bin 'navak.exe')) { (& (Join-Path $bin 'navak.exe') --version 2>&1 | Out-String).Trim() } else { '' }
    if ($version -eq "navak $V2") { break }
    Start-Sleep -Milliseconds 500
} while ((Get-Date) -lt $deadline)
Check 'update' 'navak --version after update' ($version -eq "navak $V2") $version
if ($enginePid) {
    Check 'update' 'old engine is gone' (-not (Test-ProcessAlive $enginePid)) "pid $enginePid alive: $(Test-ProcessAlive $enginePid)"
}
$hooks = Show-HookLog 'update'
Check 'update' 'obsolete hook asked the engine to get ready' ($hooks -match 'ok   navak engine prepare-update') 'hooks.log'
Check 'update' 'engine saved everything and exited before the files were replaced' ($hooks -match 'ready for replacement: true') 'prepare-update result in hooks.log'
Check 'update' 'updated hook ran on the new version' ($hooks -match "Updated $([regex]::Escape($V2))") 'hooks.log'
Check 'update' 'no hook step failed' ($hooks -cnotmatch ' FAIL ') 'hooks.log'
$entry = Get-ItemProperty -LiteralPath $uninstallKey -ErrorAction SilentlyContinue
Check-Payload 'update'
Check 'update' 'entry shows version 2' ($null -ne $entry -and $entry.DisplayVersion -eq $V2) "DisplayVersion=$(if ($entry) { $entry.DisplayVersion })"
Check 'update' 'PATH entry kept' (Test-PathEntry $bin) "Path=$(Get-UserPath)"
$run = Get-RunValue
Check 'update' 'autostart the user turned off stays off after the update' (-not $run) "Run\Navak=$run"
Check 'update' 'the user''s autostart choice kept' ((Get-Choice) -eq 'off') "choice '$(Get-Choice)'"
Check 'update' 'no hook turned autostart on during the update' ($hooks -notmatch 'Updated [\s\S]*autostart on unless') 'hooks.log'
$links = @(Get-Shortcuts)
Check 'update' 'shortcut still there' ($links.Count -gt 0) ($(if ($links) { $links -join '; ' } else { 'none' }))
foreach ($m in $markers) { Check 'update' 'user data kept' (Test-Path $m) $m }

Section 'engine from the installed copy (version 2)'
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'start') 60
Check 'engine2' 'navak engine start after update' ($r.Code -eq 0) $r.Out
$enginePid = Get-EnginePid
Check 'engine2' 'engine answers engine status' ($null -ne $enginePid) "pid $enginePid"
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('--no-autostart', 'engine', 'status') 30
Check 'engine2' 'engine reports version 2' ($r.Out -match [regex]::Escape($V2)) 'see output above'
if ($enginePid) {
    Check 'engine2' 'tray icon the user turned off stays off after the update' (-not (Test-TrayWindow $enginePid 5)) "class $trayClass, pid $enginePid"
}
$cfg = Get-Content -LiteralPath (Join-Path $env:NAVAK_HOME 'config\config.toml') -Raw -ErrorAction SilentlyContinue
Check 'engine2' 'tray.enabled = false kept in config.toml' ($cfg -match '(?ms)^\[tray\]\s*\r?\nenabled\s*=\s*false') 'config\config.toml'
# On again, so the uninstall below has an entry to remove.
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'autostart', 'on') 30
Check 'engine2' 'navak engine autostart on' ($r.Code -eq 0 -and (Get-RunValue) -like "*$bin*") "Run\Navak=$(Get-RunValue)"
}

# ---------------------------------------------------------------------------
Section 'uninstall (engine left running)'
Check 'uninstall' 'autostart is on before the uninstall' ((Get-RunValue) -like "*$bin*") "Run\Navak=$(Get-RunValue)"
$homeBefore = Get-HomeFiles
$choiceBefore = Get-Choice
Info 'uninstall' 'files in the engine home before the uninstall' ($homeBefore -join ', ')
$entry = Get-ItemProperty -LiteralPath $uninstallKey -ErrorAction SilentlyContinue
$quiet = if ($entry) { $entry.QuietUninstallString } else { "`"$updater`" --uninstall --silent" }
$exe = ($quiet -replace '^"([^"]+)".*$', '$1')
$rest = @(($quiet -replace '^"[^"]+"\s*', '') -split '\s+' | Where-Object { $_ })
$r = Invoke-Logged $exe ($rest + @('--verbose', '--log', (Join-Path $WorkDir 'uninstall.log'))) 300
Check 'uninstall' 'QuietUninstallString exit code' ($r.Code -eq 0) "$quiet -> exit $($r.Code) in $($r.Ms) ms"
# Update.exe deletes itself a few seconds after it exits.
$deadline = (Get-Date).AddSeconds(30)
while ((Test-Path $installRoot) -and @(Get-ChildItem -LiteralPath $installRoot -Force -ErrorAction SilentlyContinue).Count -gt 0 -and (Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 1
}
Start-Sleep -Seconds 5
# @() around the whole if: an if expression unrolls an empty array to $null.
$leftInRoot = @(if (Test-Path $installRoot) { Get-ChildItem -LiteralPath $installRoot -Recurse -Force | ForEach-Object FullName })
Check 'uninstall' 'install folder emptied' ($leftInRoot.Count -eq 0) ("exists {0}; left: {1}" -f (Test-Path $installRoot), ($leftInRoot -join ', '))
Info 'uninstall' 'install folder itself' "exists after uninstall: $(Test-Path $installRoot)"
if ($enginePid) {
    Check 'uninstall' 'engine is gone' (-not (Test-ProcessAlive $enginePid)) "pid $enginePid alive: $(Test-ProcessAlive $enginePid)"
}
Check 'uninstall' 'Apps & features entry removed' (-not (Test-Path $uninstallKey)) $uninstallKey
$links = @(Get-Shortcuts)
Check 'uninstall' 'shortcuts removed' ($links.Count -eq 0) ($(if ($links) { $links -join '; ' } else { 'none' }))
Check 'uninstall' 'PATH entry removed' (-not (Test-PathEntry $bin)) "Path=$(Get-UserPath)"
$run = Get-RunValue
Check 'uninstall' 'autostart entry removed' (-not $run) "Run\Navak=$run"
Check 'uninstall' 'toast identity removed' (-not (Test-Path $aumidKey)) $aumidKey
$hooks = Show-HookLog 'uninstall'
Check 'uninstall' 'uninstall hook ran' ($hooks -match 'Uninstall \S*: .*installed layout: true') 'hooks.log'
Check 'uninstall' 'no hook step failed' ($hooks -cnotmatch ' FAIL ') 'hooks.log'
foreach ($m in $markers) { Check 'uninstall' 'user data kept' (Test-Path $m) $m }
$homeAfter = Get-HomeFiles
$lost = @($homeBefore | Where-Object { $homeAfter -notcontains $_ })
Check 'uninstall' 'engine home (database, history, settings) kept' ($homeBefore.Count -gt 0 -and $lost.Count -eq 0) ("{0} files before, lost: {1}" -f $homeBefore.Count, ($lost -join ', '))
Check 'uninstall' 'the user''s autostart choice kept' ((Get-Choice) -eq $choiceBefore) "choice '$(Get-Choice)', before '$choiceBefore'"

# The data markers existed before the first snapshot, so they are not part of the comparison.

& (Join-Path $here 'install-diff.ps1') -Snapshot (Join-Path $WorkDir 'after.json')
if ($LASTEXITCODE) { throw 'Could not capture the post-uninstall snapshot' }
$knownLog = '^' + [regex]::Escape("file:$(Join-Path $env:LOCALAPPDATA 'velopack')") + '\z'
& (Join-Path $here 'install-diff.ps1') -Before (Join-Path $WorkDir 'before.json') -After (Join-Path $WorkDir 'after.json') -Known $knownLog
Check 'uninstall' 'registry and folders as before install (install-diff.ps1)' ($LASTEXITCODE -eq 0) 'see install-diff output above'

# ---------------------------------------------------------------------------
Section "install $V1 again over the kept data"
$hookLogBefore = if (Test-Path $hookLog) { (Get-Content $hookLog -Raw).Length } else { 0 }
$r = Invoke-Logged $SetupV1 @('--silent', '--verbose', '--log', (Join-Path $WorkDir 'setup-again.log')) 300
Check 'reinstall' 'Setup.exe --silent exit code' ($r.Code -eq 0) "exit $($r.Code) in $($r.Ms) ms"
Check-Payload 'reinstall'
$hooks = if (Test-Path $hookLog) { (Get-Content $hookLog -Raw).Substring($hookLogBefore) } else { '' }
Write-Host "--- hook log of the second install ---"; Write-Host $hooks
# The user's last choice was "on" (or none, with -InstallOnly): the default applies again.
Check 'reinstall' 'autostart registered again' ((Get-RunValue) -like "*$bin\navak-engine.exe*") "Run\Navak=$(Get-RunValue)"
$homeAgain = Get-HomeFiles
$lost = @($homeBefore | Where-Object { $homeAgain -notcontains $_ })
Check 'reinstall' 'engine home still complete' ($lost.Count -eq 0) "lost: $($lost -join ', ')"
foreach ($m in $markers) { Check 'reinstall' 'user data kept' (Test-Path $m) $m }
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('engine', 'start') 60
Check 'reinstall' 'engine starts on the kept data' ($r.Code -eq 0) $r.Out
$enginePid = Get-EnginePid
Check 'reinstall' 'engine answers engine status' ($null -ne $enginePid) "pid $enginePid"
$r = Invoke-Logged (Join-Path $bin 'navak.exe') @('--no-autostart', 'sessions') 30
Check 'reinstall' 'sessions list reads the kept database' ($r.Code -eq 0) "exit $($r.Code)"
$entry = Get-ItemProperty -LiteralPath $uninstallKey -ErrorAction SilentlyContinue
$quiet = if ($entry) { $entry.QuietUninstallString } else { "`"$updater`" --uninstall --silent" }
$exe = ($quiet -replace '^"([^"]+)".*$', '$1')
$rest = @(($quiet -replace '^"[^"]+"\s*', '') -split '\s+' | Where-Object { $_ })
$r = Invoke-Logged $exe ($rest + @('--verbose', '--log', (Join-Path $WorkDir 'uninstall-again.log'))) 300
Check 'reinstall' 'second uninstall exit code' ($r.Code -eq 0) "exit $($r.Code)"
$deadline = (Get-Date).AddSeconds(30)
while ((Test-Path $installRoot) -and @(Get-ChildItem -LiteralPath $installRoot -Force -ErrorAction SilentlyContinue).Count -gt 0 -and (Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 1
}
Check 'reinstall' 'autostart entry removed by the second uninstall' (-not (Get-RunValue)) "Run\Navak=$(Get-RunValue)"
$homeLast = Get-HomeFiles
$lost = @($homeBefore | Where-Object { $homeLast -notcontains $_ })
Check 'reinstall' 'engine home kept after the second uninstall' ($lost.Count -eq 0) "lost: $($lost -join ', ')"
foreach ($m in $markers) { Check 'reinstall' 'user data kept after the second uninstall' (Test-Path $m) $m }

# ---------------------------------------------------------------------------
Section 'summary'
$results | Format-Table -AutoSize -Wrap Stage, Result, Check, Fact | Out-String -Width 220 | Write-Host
$results | ConvertTo-Json -Depth 3 | Set-Content (Join-Path $WorkDir 'results.json') -Encoding utf8
$failed = @($results | Where-Object Result -eq 'FAIL')
Write-Host ("installer-smoke: {0} PASS, {1} FAIL, {2} INFO" -f @($results | Where-Object Result -eq 'PASS').Count, $failed.Count, @($results | Where-Object Result -eq 'INFO').Count)
if ($failed) { exit 1 }
exit 0
