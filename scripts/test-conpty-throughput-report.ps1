$ErrorActionPreference='Stop'
$checker=Join-Path $PSScriptRoot 'check-conpty-throughput-report.ps1'
function Test-Case([string]$Name,[string]$Report,[bool]$Expected,[string]$Profile='release') {
    $accepted=$true
    try { & $checker -Report $Report -Profile $Profile | Out-Null }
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

# Use the exact system shell times from the 0.1.1 package build.
$systemFast='elapsed_ms=1000 budget_ms=60000 within_budget=true'
$systemCmd='burst producer=cmd-type backend=system bytes=52428830 '
$systemRaw='burst producer=windows-cmd backend=system bytes=52428830 '
$systemBatch='burst producer=batch backend=system bytes=52428830 '
$systemSlow='elapsed_ms=61003 budget_ms=60000 within_budget=false'
$sample=$normal.Replace($systemCmd+$systemFast,$systemCmd+$systemSlow).Replace(
    $systemRaw+$systemFast,$systemRaw+'elapsed_ms=58175 budget_ms=60000 within_budget=true')
Test-Case 'only system release shell latency is advisory' $sample $true
$timing = & $checker -Report $sample -Profile release
if ($timing.elapsedMs -ne 61003 -or $timing.controlMs -ne 58175 -or $timing.met) {
    throw 'The system shell budget miss must be reported with its Windows control.'
}
foreach ($elapsedMs in 59999,60000) {
    $expected = $elapsedMs -lt 60000
    $actual = "elapsed_ms=$elapsedMs budget_ms=60000 within_budget=$($expected.ToString().ToLowerInvariant())"
    $timing = & $checker -Report $sample.Replace($systemSlow,$actual) -Profile release
    if ($timing.met -ne $expected) { throw "Wrong advisory result at $elapsedMs ms." }
}
Test-Case 'system batch still enforced' ($sample.Replace($systemBatch+$systemFast,$systemBatch+$systemSlow)) $false
Test-Case 'system shell still needs the final marker' ($sample.Replace($systemSlow+' exit=Ok(0) final_line=true',$systemSlow+' exit=Ok(0) final_line=false')) $false
Test-Case 'system shell still needs a successful exit' ($sample.Replace($systemSlow+' exit=Ok(0)',$systemSlow+' exit=Ok(1)')) $false
Test-Case 'system shell observation still required' ($sample.Replace($systemCmd,'missing ')) $false
$debug=$normal.Replace('budget_ms=60000','budget_ms=180000').Replace('budget_ms=15000','budget_ms=90000')
Test-Case 'debug budgets' $debug $true debug
Test-Case 'system debug shell budget still enforced' ($debug.Replace(
    $systemCmd+'elapsed_ms=1000 budget_ms=180000 within_budget=true',
    $systemCmd+'elapsed_ms=180001 budget_ms=180000 within_budget=false')) $false debug
