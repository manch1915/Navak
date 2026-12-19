# Time from process creation to the first presented frame of navak-app.
#
#   powershell -File scripts\app-startup.ps1 [-Runs 10]
#
# Needs a release build (`just app-startup` builds first). Each run starts the
# window with --measure-startup, which prints one FIRST_FRAME line and exits.
# The window is shown without taking focus. Prints every run and the
# min / median / max of both clocks.
param([int]$Runs = 10)

$ErrorActionPreference = 'Stop'
# Check windows never come to the front: off screen, no taskbar button, no
# activation (navak-app reads this; see --offscreen).
$env:NAVAK_TEST_OFFSCREEN = '1'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\navak-app.exe'
if (-not (Test-Path $exe)) { throw "build first: cargo build --release -p navak-app ($exe)" }

$epoch = [datetime]::new(1970, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
$outDir = Join-Path ([IO.Path]::GetTempPath()) "navak-app-startup-$PID"
New-Item -ItemType Directory -Force $outDir | Out-Null

function Get-Summary([double[]]$values) {
    $sorted = @($values | Sort-Object)
    $n = $sorted.Count
    $median = if ($n % 2) { $sorted[($n - 1) / 2] } else { ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2 }
    'min={0:N1} median={1:N1} max={2:N1}' -f $sorted[0], $median, $sorted[$n - 1]
}

$fromCreation = @()
$inProcess = @()
try {
    for ($run = 1; $run -le $Runs; $run++) {
        $stdout = Join-Path $outDir "run-$run.txt"
        $p = Start-Process -FilePath $exe -ArgumentList '--measure-startup' -PassThru `
            -RedirectStandardOutput $stdout -RedirectStandardError "$stdout.err"
        # Cache the handle now: without it ExitCode reads as empty after exit.
        $null = $p.Handle
        # Kernel creation time, read while the process handle is fresh.
        $created = $p.StartTime.ToUniversalTime()
        if (-not $p.WaitForExit(30000)) { $p.Kill(); throw "run $run timed out (minimised windows get no frames)" }
        if ($p.ExitCode -ne 0) { throw "run $run exited with $($p.ExitCode): $(Get-Content "$stdout.err" -Raw)" }
        $line = Get-Content $stdout | Where-Object { $_ -like 'FIRST_FRAME*' } | Select-Object -First 1
        if (-not $line) { throw "run ${run}: no FIRST_FRAME line" }
        $inMs = [double]::Parse([regex]::Match($line, 'in_process_ms=([\d.]+)').Groups[1].Value, [Globalization.CultureInfo]::InvariantCulture)
        $frameNs = [decimal]([regex]::Match($line, 'unix_ns=(\d+)').Groups[1].Value)
        $createdNs = [decimal](($created - $epoch).Ticks) * 100
        $creationMs = [double](($frameNs - $createdNs) / 1e6)
        $fromCreation += $creationMs
        $inProcess += $inMs
        '[{0,2}] from_creation_ms={1:N1} in_process_ms={2:N1}' -f $run, $creationMs, $inMs
    }
} finally {
    Remove-Item -Recurse -Force $outDir -ErrorAction SilentlyContinue
}

"exe_size_mb={0:N2} runs=$Runs" -f ((Get-Item $exe).Length / 1MB)
"from_creation_ms $(Get-Summary $fromCreation)"
"in_process_ms    $(Get-Summary $inProcess)"
