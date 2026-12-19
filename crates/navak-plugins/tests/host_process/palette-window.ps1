param([Parameter(Mandatory)][string]$CaseDir, [Parameter(Mandatory)][string]$BinDir, [switch]$PrivateStorage)
$ErrorActionPreference = 'Stop'
$BinDir = (Resolve-Path -LiteralPath $BinDir).Path
foreach ($file in 'navak-engine.exe','navak.exe','navak-plugin-host.exe','navak-app.exe') {
    if (!(Test-Path -LiteralPath "$BinDir/$file")) { throw "Missing packaged $file" }
}
$env:PSModuleAnalysisCachePath = Join-Path $CaseDir 'powershell-module-cache'
$keep = 'PSModuleAnalysisCachePath','SystemRoot','WINDIR','SystemDrive','ComSpec','PROCESSOR_ARCHITECTURE','NUMBER_OF_PROCESSORS','PATHEXT','ProgramFiles','ProgramFiles(x86)','ProgramW6432','PSModulePath'
foreach ($v in Get-ChildItem Env:) {
    if ($keep -notcontains $v.Name) { [Environment]::SetEnvironmentVariable($v.Name,$null,'Process') }
}
$env:PATH = "$BinDir;$env:SystemRoot/System32;$env:SystemRoot"
foreach ($key in 'HOME','USERPROFILE','APPDATA','LOCALAPPDATA','TEMP','TMP','CODEX_HOME','CLAUDE_CONFIG_DIR') {
    [Environment]::SetEnvironmentVariable($key,[IO.Directory]::CreateDirectory("$CaseDir/profile/$key").FullName,'Process')
}
$token = [guid]::NewGuid().ToString('N')
$env:NAVAK_HOME = "$CaseDir/home"
$env:NAVAK_SECRET_PREFIX = "NavakTest/palette-$token/"
$env:NAVAK_AUTOSTART_VALUE = "NavakTest-palette-$token"
$env:NAVAK_PIPE = "\\.\pipe\navak-test-palette-$token"
$env:NAVAK_CODEX_PATH = "$CaseDir/missing-codex.exe"
$env:NAVAK_CODEX = $env:NAVAK_CODEX_PATH
$env:NAVAK_TEST_OFFSCREEN = '1'
$history = [IO.Directory]::CreateDirectory("$CaseDir/history").FullName
[IO.File]::WriteAllLines("$env:NAVAK_HOME/config/config.toml",@('schema_version = 4','[claude]',"path = '$CaseDir/missing-claude.exe'",'[history]',"projects_dir = '$history'",'rescan_minutes = 0','[notifications]','enabled = false','[tray]','enabled = false'))
Add-Type 'using System; using System.Runtime.InteropServices; public static class PaletteFocus { [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow(); }'
$before = [PaletteFocus]::GetForegroundWindow()
$engine = Start-Process "$BinDir/navak-engine.exe" '--foreground' -WorkingDirectory $CaseDir -WindowStyle Hidden -PassThru -RedirectStandardError "$CaseDir/engine.err"
function Invoke-Plugin([string[]]$Arguments) {
    $json = & "$BinDir/navak.exe" --no-autostart plugins @Arguments --json
    if ($LASTEXITCODE) { throw "Plugin request failed $($Arguments[0])" }
    ($json | ConvertFrom-Json).plugin
}
# PowerShell is outside the installed bundle. Its direct IPC calls must be refused.
function Invoke-Installed($operation) {
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', "navak-test-palette-$token", [IO.Pipes.PipeDirection]::InOut,[IO.Pipes.PipeOptions]::Asynchronous)
    try {
        $pipe.Connect(5000)
        $writer = [IO.StreamWriter]::new($pipe, [Text.UTF8Encoding]::new($false))
        $writer.AutoFlush = $true
        $reader = [IO.StreamReader]::new($pipe)
        $hello = @{id=1;method='hello';params=@{protocol_version=@{major=1;minor=72};client_name='palette-fixture';client_version='0'}}
        foreach ($message in $hello,@{id=2;method='plugins.manage';params=$operation}) {
            $writer.WriteLine(($message | ConvertTo-Json -Depth 5 -Compress))
            $read = $reader.ReadLineAsync()
            if (!$read.Wait(15000)) { throw 'Plugin IPC deadline' }
            $answer = $read.Result | ConvertFrom-Json
            if ($answer.id -ne $message.id) { throw 'Unexpected IPC reply' }
        }
        $answer
    } finally { $pipe.Dispose() }
}
function Assert-StorageRefused([string]$Id, [string]$Review, [string]$Log) {
    $refusal = Start-Process "$BinDir/navak.exe" -ArgumentList @('--no-autostart','plugins','render-panel',$Id,'count','--review',$Review) -WorkingDirectory $CaseDir -WindowStyle Hidden -PassThru -Wait -RedirectStandardError $Log -RedirectStandardOutput "$Log.out"
    if (!$refusal.ExitCode -or !(Select-String -LiteralPath $Log -SimpleMatch 'the plugin changed; inspect its current version' -Quiet)) {
        throw "Expected the installed engine to refuse the retired or disabled plugin ($($refusal.ExitCode))"
    }
}
function Test-Palette([string]$Theme,[string]$Steps,[scriptblock]$BeforeSelection) {
    $log = "$CaseDir/$Theme-$([guid]::NewGuid().ToString('N')).out"
    $app = Start-Process "$BinDir/navak-app.exe" -ArgumentList @('--offscreen','--no-focus','--no-engine-start',"--theme=$Theme",("`"--palette-act=$Steps`"")) -WorkingDirectory $CaseDir -WindowStyle Hidden -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    try {
        if ($BeforeSelection) {
            $until = [DateTime]::UtcNow.AddSeconds(90)
            while (!(Select-String -LiteralPath $log -SimpleMatch -Pattern 'step=until(hits=1)' -Quiet)) {
                if ($app.HasExited -or [DateTime]::UtcNow -gt $until) {throw 'Command row did not appear'}
                Start-Sleep -Milliseconds 20
            }
            & $BeforeSelection
        }
        if (!$app.WaitForExit(120000)) { throw 'Offscreen palette deadline' }
        if ($app.ExitCode -or !(Select-String -LiteralPath $log -SimpleMatch -Pattern 'PALETTE failed=0' -Quiet) -or !(Select-String -LiteralPath $log -SimpleMatch -Pattern 'PALETTE done' -Quiet)) { throw ((@(Select-String -LiteralPath $log -SimpleMatch 'PALETTE expect_failed' | ForEach-Object Line) + @(Get-Content $log -Tail 6)) -join [Environment]::NewLine) }
        if ([PaletteFocus]::GetForegroundWindow() -ne $before) { throw 'Foreground window changed' }
    } finally {
        if (!$app.HasExited) { $app.Kill(); $app.WaitForExit() }
    }
}
try {
    $deadline = [DateTime]::UtcNow.AddSeconds(60)
    while ($true) {
        if ($engine.HasExited) { throw 'Isolated engine exited' }
        try { $null = Invoke-Plugin @('list'); break } catch {
            if ([DateTime]::UtcNow -gt $deadline) { throw }
            Start-Sleep -Milliseconds 150
        }
    }
    if ($PrivateStorage) {
        $id = 'storage-fixture'
        $pkg = Join-Path $CaseDir 'storage-fixture.navakplugin'
        $preview = Invoke-Plugin @('inspect',$pkg)
        if (@($preview.operations).Count -ne 1 -or @($preview.operations)[0] -ne 'storage') { throw 'Unexpected requested rights' }
        $installed = Invoke-Plugin @('install',$pkg,'--review',$preview.review)
        if ($installed.enabled) { throw 'Storage was enabled before confirmation' }
        Assert-StorageRefused $id $installed.review "$CaseDir/before-enable.log"
        $active = Invoke-Plugin @('enable',$id,'--review',$installed.review)
        if (!$active.enabled) { throw 'Storage confirmation missing' }
        foreach ($theme in 'dark','light') {
            Test-Palette $theme 'key:ctrl-k,until:extensions=1,type:>Check storage-fixture,until:hits=1,key:enter,until:extensions_finished=1,expect:last=plugin:storage-fixture:check,expect:runs=1,quit'
        }
        $disabled = Invoke-Plugin @('disable',$id,'--review',$active.review)
        if ($disabled.enabled) { throw 'Storage still enabled' }
        Assert-StorageRefused $id $active.review "$CaseDir/after-disable.log"
        return
    }
    foreach ($id in 'hello','first','second-zqxj') {
        $pkg = "$CaseDir/$id.navakplugin"
        $preview = Invoke-Plugin @('inspect',$pkg)
        $installed = Invoke-Plugin @('install',$pkg,'--review',$preview.review)
        $active = Invoke-Plugin @('enable',$id,'--review',$installed.review)
        if (!$active.enabled) { throw "Installation disabled $id" }
        if ($id -eq 'hello') {
            Test-Palette light 'key:ctrl-k,until:activated=1,expect:extensions=0,key:escape,expect:runs=0,quit'
        }
    }
    foreach ($theme in 'light','dark','contrast') {
        Test-Palette $theme 'key:ctrl-k,until:extensions=2,key:ctrl-k,expect:palette=closed,expect:runs=0,key:ctrl-k,until:activated=3,type:>,key:pagedown,key:up,type:>Check second-zqxj,until:hits=1,until:rechecked=true,expect:activated=3,key:enter,until:extensions_finished=1,expect:last=plugin:second-zqxj:check,wait:20,expect:runs=1,expect:extensions_finished=1,quit'
    }
    foreach ($action in 'list_commands','run_command') {
        $operation = @{action=$action;id='second-zqxj';review=$active.review}
        if ($action -eq 'run_command') {$operation.command='check'}
        if ((Invoke-Installed $operation).error.code -ne 'forbidden') {throw 'Non-owner plugin request was not refused'}
    }
    $removedSteps = 'key:ctrl-k,until:activated=3,type:>Check second-zqxj,until:hits=1,until:hits=0,key:enter,expect:extensions_finished=0,expect:runs=0,quit'
    Test-Palette dark $removedSteps {
        $script:disabled = Invoke-Plugin @('disable','second-zqxj','--review',$active.review)
    }
    $active = Invoke-Plugin @('enable','second-zqxj','--review',$script:disabled.review)
    Test-Palette dark $removedSteps {
        [IO.File]::Copy("$CaseDir/rotated.toml","$env:NAVAK_HOME/config/plugins.toml",$true)
    }
} finally {
    if (!$engine.HasExited) {
        & "$BinDir/navak.exe" --no-autostart engine stop *> "$CaseDir/stop-engine.log"
        if (!$engine.WaitForExit(12000)) { $engine.Kill(); $engine.WaitForExit() }
    }
}
