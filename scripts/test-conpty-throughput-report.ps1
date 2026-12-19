$ErrorActionPreference='Stop'
$checker=Join-Path $PSScriptRoot 'check-conpty-throughput-report.ps1'
function Test-Case([string]$Name,[string]$Report,[bool]$Expected) {
    $accepted=$true
    try { & $checker -Report $Report -Profile release | Out-Null }
    catch { $accepted=$false }
    if ($accepted -ne $Expected) {throw "Unexpected report verdict for $Name."}
}
$normal=(@(foreach($backend in 'system','bundled') {
    $budget=@{system=60000;bundled=15000}[$backend]
    foreach($producer in 'batch','windows-cmd','cmd-type') {
        $extra=if($producer -eq 'windows-cmd'){'vt_bytes=99'}else{'changes=10'}
        "burst producer=$producer backend=$backend bytes=52428830 elapsed_ms=1000 budget_ms=$budget within_budget=true exit=Ok(0) final_line=true $extra"
    }
}) -join "`n")
$slow='elapsed_ms=16000 budget_ms=15000 within_budget=false'
$fast='elapsed_ms=1000 budget_ms=15000 within_budget=true'
$cmd='burst producer=cmd-type backend=bundled bytes=52428830 '
$raw='burst producer=windows-cmd backend=bundled bytes=52428830 '
$batch='burst producer=batch backend=bundled bytes=52428830 '
$na='cmd-limit backend=bundled applicable=false reason=raw-windows-cmd-exceeded-original-budget'
$slowCmd=$normal.Replace($cmd+$fast,$cmd+$slow)
$bothSlow=$slowCmd.Replace($raw+$fast,$raw+$slow)
Test-Case 'all within' $normal $true
Test-Case 'Navak exceeds a feasible target' $slowCmd $false
Test-Case 'slow raw baseline without explanation' $bothSlow $false
Test-Case 'slow raw baseline and cmd' ($bothSlow+"`n"+$na) $true
Test-Case 'slow raw baseline and fast cmd' ($normal.Replace($raw+$fast,$raw+$slow)+"`n"+$na) $true
Test-Case 'batched limit remains unconditional' (($bothSlow+"`n"+$na).Replace($batch+$fast,$batch+$slow)) $false
Test-Case 'mislabelled within_budget' $normal.Replace($cmd+$fast,$cmd+'elapsed_ms=16000 budget_ms=15000 within_budget=true') $false
Test-Case 'missing Windows baseline' $normal.Replace($raw,'missing ') $false
Test-Case 'missing drained stream' $normal.Replace('vt_bytes=99','vt_bytes=0') $false
Test-Case 'missing terminal marker' $normal.Replace('final_line=true','final_line=false') $false
Test-Case 'nonzero exit' $normal.Replace('exit=Ok(0)','exit=Ok(1)') $false
Test-Case 'duplicate result' ($normal+"`n"+$normal) $false
