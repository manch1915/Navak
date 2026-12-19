# Prepare a disposable Windows Sandbox installer check. The host invocation only stages files.
[CmdletBinding(DefaultParameterSetName = 'Prepare')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Prepare')] [string]$Setup,
    [Parameter(Mandatory, ParameterSetName = 'Prepare')] [ValidateNotNullOrEmpty()] [string]$Version,
    [Parameter(ParameterSetName = 'Prepare')] [string]$OutputDirectory = (Join-Path $PSScriptRoot '../.local/installer-sandbox'),
    [Parameter(Mandatory, ParameterSetName = 'Guest')] [switch]$Guest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$guestInput = 'C:\NavakCheck\Input'
$guestResults = 'C:\NavakCheck\Results'

if ($Guest) {
    if ($PSScriptRoot -ne $guestInput -or
        [Security.Principal.WindowsIdentity]::GetCurrent().Name.Split('\')[-1] -ne 'WDAGUtilityAccount') {
        throw 'Run the generated .wsb file in Windows Sandbox.'
    }
    $runId = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N')
    $output = [IO.Directory]::CreateDirectory((Join-Path $guestResults $runId)).FullName
    $work = Join-Path 'C:\NavakCheck\Work' $runId
    $report = [ordered]@{ scenario = 'install-only'; version = ''; setupSha256 = ''; guestBuild = 0
        windows10Client = $false; smokeExit = $null; checksPassed = $false; windows10Passed = $false }
    try {
        $metadata = Get-Content -LiteralPath (Join-Path $guestInput 'fixture.json') -Raw | ConvertFrom-Json
        $report.version = $metadata.version
        $setupFile = Join-Path $guestInput 'Setup.exe'
        $report.setupSha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $setupFile).Hash
        if ($report.setupSha256 -ne $metadata.sha256) { throw 'The installer differs from the staged input.' }
        $system = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $report.guestBuild = [int]$system.CurrentBuildNumber
        $report.windows10Client = $system.InstallationType -eq 'Client' -and
            $report.guestBuild -ge 10240 -and $report.guestBuild -lt 22000

        if (!$report.windows10Client) { throw 'A Windows 10 client guest is required for this install check.' }

        $env:NAVAK_TEST_OFFSCREEN = '1'
        $shell = Join-Path $PSHOME 'powershell.exe'
        & $shell -NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File (Join-Path $guestInput 'installer-smoke.ps1') -InstallOnly -SetupV1 $setupFile -V1 $metadata.version -WorkDir $work *> (Join-Path $output 'smoke.log')
        $report.smokeExit = $LASTEXITCODE
        $checks = Join-Path $work 'results.json'
        if (Test-Path -LiteralPath $checks -PathType Leaf) {
            Copy-Item -LiteralPath $checks -Destination (Join-Path $output 'checks.json')
            $rows = Get-Content -LiteralPath $checks -Raw | ConvertFrom-Json
            $report.checksPassed = $report.smokeExit -eq 0 -and
                (& (Join-Path $guestInput 'install-report.ps1') -Rows $rows)
        }
        $report.windows10Passed = $report.windows10Client -and $report.checksPassed
    } catch {
        $_.Exception.Message | Set-Content -LiteralPath (Join-Path $output 'error.txt') -Encoding UTF8
    } finally {
        $partial = Join-Path $output 'result.json.partial'
        $report | ConvertTo-Json | Set-Content -LiteralPath $partial -Encoding UTF8
        Move-Item -LiteralPath $partial -Destination (Join-Path $output 'result.json')
    }
    if (!$report.windows10Passed) { exit 1 }
    exit 0
}

$installer = Get-Item -LiteralPath $Setup
if ($installer.PSIsContainer -or $installer.Extension -ne '.exe') { throw 'Pass the Velopack Setup.exe file.' }
$parent = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$run = Join-Path $parent ([guid]::NewGuid().ToString('N'))
$inputDir = [IO.Directory]::CreateDirectory((Join-Path $run 'input')).FullName
$resultsDir = [IO.Directory]::CreateDirectory((Join-Path $run 'results')).FullName
$copy = Join-Path $inputDir 'Setup.exe'
Copy-Item -LiteralPath $installer.FullName -Destination $copy
foreach ($name in 'installer-sandbox.ps1', 'installer-smoke.ps1', 'check-dist-files.ps1', 'install-diff.ps1', 'install-report.ps1', 'install-only-checks.txt') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination (Join-Path $inputDir $name)
}
@{ version = $Version; sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $copy).Hash } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $inputDir 'fixture.json') -Encoding UTF8

# Use absolute paths and XML-escape the host directory names, including ampersands.
$inputXml = [Security.SecurityElement]::Escape($inputDir)
$resultsXml = [Security.SecurityElement]::Escape($resultsDir)
$config = @"
<Configuration>
  <Networking>Disable</Networking>
  <AudioInput>Disable</AudioInput>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>$inputXml</HostFolder><SandboxFolder>$guestInput</SandboxFolder><ReadOnly>true</ReadOnly>
    </MappedFolder>
    <MappedFolder>
      <HostFolder>$resultsXml</HostFolder><SandboxFolder>$guestResults</SandboxFolder><ReadOnly>false</ReadOnly>
    </MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy RemoteSigned -File $guestInput\installer-sandbox.ps1 -Guest</Command>
  </LogonCommand>
</Configuration>
"@
$wsb = Join-Path $run 'installer.wsb'
[IO.File]::WriteAllText($wsb, $config, [Text.UTF8Encoding]::new($false))
Write-Output $wsb
