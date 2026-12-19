# Runs the whole prototype: standalone measurements (both hosting modes)
# and every embedding variant next to a gpui window. All windows stay off
# screen and never activate; results go to results/.
#
#   pwsh -NoProfile -WindowStyle Hidden -File run-matrix.ps1 [-Profile release]
param([string]$Profile = "release")

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$bin = Join-Path $PSScriptRoot "target\$Profile"
New-Item -ItemType Directory -Force results | Out-Null
$log = Join-Path $PSScriptRoot "results\matrix.txt"
"run $(Get-Date -Format s) profile=$Profile" | Set-Content $log

function Invoke-Case([string]$program, [string[]]$arguments) {
    & (Join-Path $bin $program) @arguments 2>&1 | Add-Content $log
    if ($LASTEXITCODE -ne 0) {
        throw "$program $($arguments -join ' ') exited with $LASTEXITCODE. See $log"
    }
}

Invoke-Case browser_runner.exe @('--runs','3','--idle-secs','10','--hosting','windowed')
Invoke-Case browser_runner.exe @('--runs','3','--idle-secs','10','--hosting','w2v')

$cases = @(
    @("--variant", "a", "--dcomp", "off", "--hosting", "windowed"),
    @("--variant", "a", "--dcomp", "off", "--hosting", "w2v"),
    @("--variant", "a", "--dcomp", "on", "--hosting", "windowed"),
    @("--variant", "a", "--dcomp", "on", "--hosting", "w2v"),
    @("--variant", "a", "--dcomp", "on", "--hosting", "windowed", "--hole"),
    @("--variant", "b", "--dcomp", "on", "--hosting", "windowed"),
    @("--variant", "b", "--dcomp", "off", "--hosting", "windowed"),
    @("--variant", "c", "--dcomp", "on", "--hosting", "windowed")
)
foreach ($c in $cases) {
    Invoke-Case browser_gpui_host.exe $c
}
"done $(Get-Date -Format s)" | Add-Content $log
