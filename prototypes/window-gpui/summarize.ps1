# Aggregates a bench.ps1 report: min / median / max of each metric across runs.
#   pwsh -File summarize.ps1 results\bench-10000-<stamp>.txt
param([Parameter(Mandatory)][string]$Report)

$culture = [Globalization.CultureInfo]::InvariantCulture
$values = @{}
function Add-Value([string]$key, [string]$raw) {
    $v = 0.0
    if ([double]::TryParse(($raw -replace ',', '.'), [Globalization.NumberStyles]::Float, $culture, [ref]$v)) {
        if (-not $values.ContainsKey($key)) { $values[$key] = New-Object System.Collections.Generic.List[double] }
        $values[$key].Add($v)
    }
}

foreach ($line in Get-Content $Report) {
    if ($line -match 'RESULT phase=(\S+)') {
        $phase = $Matches[1]
        foreach ($m in [regex]::Matches($line, '(\w+)=([-\d.,]+)')) {
            if ($m.Groups[1].Value -notin 'phase', 'messages', 'run') { Add-Value "$phase.$($m.Groups[1].Value)" $m.Groups[2].Value }
        }
    } elseif ($line -match 'EXTERNAL after=(\S+)') {
        $cp = $Matches[1]
        foreach ($m in [regex]::Matches($line, '(\w+_mb)=([-\d.,\s]+?)(?=\s\w+=|$)')) { Add-Value "mem.$cp.$($m.Groups[1].Value)" ($m.Groups[2].Value -replace '\s', '') }
    } elseif ($line -match 'CHECKPOINT name=(\S+)') {
        $cp = $Matches[1]
        foreach ($m in [regex]::Matches($line, '(\w+_mb)=([\d.]+)')) { Add-Value "self.$cp.$($m.Groups[1].Value)" $m.Groups[2].Value }
    } elseif ($line -match 'creation_to_first_frame_ms=([\d.,]+)') {
        Add-Value 'startup.creation_to_first_frame_ms' $Matches[1]
        if ($line -match 'in_process_ms=([\d.]+)') { Add-Value 'startup.in_process_ms' $Matches[1] }
    }
}

foreach ($key in ($values.Keys | Sort-Object)) {
    $s = $values[$key] | Sort-Object
    $median = $s[[int][Math]::Floor(($s.Count - 1) / 2)]
    if ($s.Count % 2 -eq 0) { $median = ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2 }
    '{0,-48} n={1} min={2:0.###} med={3:0.###} max={4:0.###}' -f $key, $s.Count, $s[0], $median, $s[-1]
}
