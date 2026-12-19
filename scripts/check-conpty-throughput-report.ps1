param([Parameter(Mandatory)][string]$Report,[Parameter(Mandatory)][ValidateSet('debug','release')][string]$Profile)
$ErrorActionPreference='Stop'
foreach ($backend in 'system','bundled') {
    $budget = if ($Profile -eq 'debug') { @{system=180000;bundled=90000}[$backend] } else { @{system=60000;bundled=15000}[$backend] }
    $within = @{}
    foreach ($producer in 'batch','windows-cmd','cmd-type') {
        $key = "burst producer=$producer backend=$backend "
        $lines = @([regex]::Matches($Report,[regex]::Escape($key)+'[^\r\n]*') | ForEach-Object Value)
        if ($lines.Count -ne 1) { throw "Expected exactly one $producer measurement on $backend." }
        $line=$lines[0]
        if ($line -notmatch 'bytes=52428830 elapsed_ms=(\d+) budget_ms=(\d+) within_budget=(true|false) exit=Ok\(0\) final_line=true\b') {
            throw "Incomplete $producer measurement on $backend."
        }
        $ms=[int64]$Matches[1]; $reportedBudget=[int64]$Matches[2]; $reportedWithin=$Matches[3] -eq 'true'
        if ($reportedBudget -ne $budget -or $reportedWithin -ne ($ms -lt $budget)) { throw "Inconsistent $producer budget on $backend." }
        if ($producer -eq 'windows-cmd' -and $line -notmatch '\bvt_bytes=[1-9]\d*\b') { throw "No drained VT output for Windows $backend." }
        $within[$producer]=$reportedWithin
    }
    if (!$within.batch) { throw "Batched producer exceeded $budget ms on $backend." }
    $reason = "cmd-limit backend=$backend applicable=false reason=raw-windows-cmd-exceeded-original-budget"
    if ($Report.Contains($reason) -eq $within['windows-cmd']) {throw "Incorrect applicability for cmd on $backend."}
    if ($within['windows-cmd'] -and !$within['cmd-type']) { throw "Navak cmd exceeded $budget ms on $backend; the Windows control met it." }
    if (!$within['windows-cmd']) { Write-Output "cmd $backend absolute budget is inapplicable on this runner: raw Windows cmd exceeded $budget ms." }
}
