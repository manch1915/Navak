# Runs the prototype unattended and samples its memory from outside.
#
#   pwsh -File bench.ps1 startup -Runs 5            # time to first frame
#   pwsh -File bench.ps1 bench -Runs 5 -Messages 10000
#   pwsh -File bench.ps1 stand -Seconds 30           # open, stand, sample
#
# Results go to stdout and to results\<mode>-<timestamp>.txt.
param(
    [Parameter(Position = 0)][ValidateSet('startup', 'bench', 'stand')][string]$Mode = 'bench',
    [int]$Runs = 5,
    [int]$Messages = 10000,
    [int]$Sessions = 5000,
    [double]$Step = 120,
    [int]$IdleSecs = 60,
    [int]$Seconds = 30,
    [string]$Extra = '',
    # Copy the exe with unbuffered I/O before each run, so the image is read from disk.
    [switch]$ColdCopy
)

$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'target\release\window-gpui.exe'
if (-not (Test-Path $exe)) { throw "build first: cargo build --release -j 3 ($exe)" }
$resultsDir = Join-Path $PSScriptRoot 'results'
New-Item -ItemType Directory -Force $resultsDir | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$report = Join-Path $resultsDir "$Mode-$Messages-$stamp.txt"

function Write-Report([string]$line) {
    Write-Output $line
    Add-Content -Path $report -Value $line -Encoding utf8
}

# Memory of a process tree, sampled from outside.
# PrivateWS = "Working Set - Private" perf counter; PrivateBytes = Private Bytes
# (commit charge); WS = total working set. GPU counters are the per-process
# "GPU Process Memory" counters of WDDM.
function Get-Memory([int]$procId) {
    $own = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$procId"
    $ownProc = Get-Process -Id $procId -ErrorAction SilentlyContinue
    $children = (@(Get-CimInstance Win32_Process -Filter "ParentProcessId=$procId") | ForEach-Object { $_.Name }) -join '+'
    $ids = @($procId) + @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$procId" | ForEach-Object { [int]$_.ProcessId })
    $privWs = 0; $privBytes = 0; $ws = 0
    foreach ($id in $ids) {
        $perf = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$id"
        if ($perf) { $privWs += [double]$perf.WorkingSetPrivate }
        $p = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($p) { $privBytes += $p.PrivateMemorySize64; $ws += $p.WorkingSet64 }
    }
    $gpuDedicated = 0; $gpuShared = 0
    try {
        $samples = (Get-Counter -ErrorAction Stop "\GPU Process Memory(pid_${procId}_*)\Dedicated Usage", "\GPU Process Memory(pid_${procId}_*)\Shared Usage").CounterSamples
        foreach ($s in $samples) {
            if ($s.Path -like '*dedicated usage') { $gpuDedicated += $s.CookedValue } else { $gpuShared += $s.CookedValue }
        }
    } catch { }
    '{0} app_private_ws_mb={1:N1} app_private_bytes_mb={2:N1} app_ws_mb={3:N1} gpu_dedicated_mb={4:N1} gpu_shared_mb={5:N1} children={6} tree_private_ws_mb={7:N1} tree_private_bytes_mb={8:N1}' -f `
        (Get-Date -Format 'HH:mm:ss'), ([double]$own.WorkingSetPrivate / 1MB), ($ownProc.PrivateMemorySize64 / 1MB), ($ownProc.WorkingSet64 / 1MB), `
        ($gpuDedicated / 1MB), ($gpuShared / 1MB), $(if ($children) { $children } else { 'none' }), ($privWs / 1MB), ($privBytes / 1MB)
}

function Start-Prototype([string]$arguments, [string]$stdout) {
    $p = Start-Process -FilePath $exe -ArgumentList $arguments -RedirectStandardOutput $stdout `
        -RedirectStandardError "$stdout.err" -PassThru -WindowStyle Normal
    # Kernel creation time of the process, read while the handle is fresh.
    $created = $p.StartTime.ToUniversalTime()
    return @($p, $created)
}

# Long runs: no console window (CREATE_NO_WINDOW via cmd), output to files.
function Start-Hidden([string]$arguments, [string]$stdout) {
    $psi = [Diagnostics.ProcessStartInfo]::new('cmd.exe', "/c `"`"$exe`" $arguments > `"$stdout`" 2> `"$stdout.err`"`"")
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $shell = [Diagnostics.Process]::Start($psi)
    for ($i = 0; $i -lt 100; $i++) {
        $child = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($shell.Id) and Name='window-gpui.exe'"
        if ($child) { return Get-Process -Id $child.ProcessId }
        Start-Sleep -Milliseconds 50
    }
    throw 'prototype did not start'
}

Add-Type @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class BenchWindows {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    public static List<string> States(uint target) {
        var res = new List<string>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
            if (p == target && IsWindowVisible(h)) res.Add("minimized=" + IsIconic(h)); return true; }, IntPtr.Zero);
        return res;
    }
}
'@
function Get-WindowStates([int]$procId) { [BenchWindows]::States([uint32]$procId) }

function Get-UnixNs([datetime]$utc) {
    return [decimal](($utc - [datetime]::new(1970, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)).Ticks) * 100
}

Write-Report "# $Mode messages=$Messages sessions=$Sessions step=$Step runs=$Runs $(Get-Date -Format o)"
Write-Report "# exe=$exe size_mb=$('{0:N2}' -f ((Get-Item $exe).Length / 1MB))"

for ($run = 1; $run -le $Runs; $run++) {
    $stdout = Join-Path $resultsDir "run-$Mode-$stamp-$run.log"
    switch ($Mode) {
        'startup' {
            if ($ColdCopy) {
                $coldDir = Join-Path $PSScriptRoot "target\cold-$run-$stamp"
                New-Item -ItemType Directory -Force $coldDir | Out-Null
                # xcopy /J copies without the file cache, so the new file's pages are not resident.
                xcopy /J /Q /Y (Join-Path $PSScriptRoot 'target\release\window-gpui.exe') "$coldDir\" | Out-Null
                $script:exe = Join-Path $coldDir 'window-gpui.exe'
            }
            $p, $created = Start-Prototype "--mode startup --messages $Messages --sessions $Sessions $Extra" $stdout
            if (-not $p.WaitForExit(60000)) { $p.Kill(); throw 'startup run timed out' }
            $line = Get-Content $stdout | Where-Object { $_ -like 'FIRST_FRAME*' } | Select-Object -First 1
            if (-not $line) { throw "no FIRST_FRAME in $stdout" }
            $unix = [decimal]([regex]::Match($line, 'unix_ns=(\d+)').Groups[1].Value)
            $fromCreation = ($unix - (Get-UnixNs $created)) / 1e6
            Write-Report ('run={0} creation_to_first_frame_ms={1:N1} {2}' -f $run, $fromCreation, $line)
        }
        'stand' {
            $p = Start-Hidden "--mode stand --stand-secs $Seconds --messages $Messages --sessions $Sessions $Extra" $stdout
            Start-Sleep -Seconds 3
            Write-Report "run=$run t=3s $(Get-Memory $p.Id)"
            Start-Sleep -Seconds ([Math]::Max(1, $Seconds - 6))
            Write-Report "run=$run t=$($Seconds - 3)s $(Get-Memory $p.Id)"
            $p.WaitForExit(30000) | Out-Null
            Get-Content $stdout | ForEach-Object { Write-Report "run=$run $_" }
        }
        'bench' {
            $p = Start-Hidden "--mode bench --messages $Messages --sessions $Sessions --step $Step --idle-secs $IdleSecs $Extra" $stdout
            $seen = 0
            $deadline = (Get-Date).AddMinutes(30)
            $lastOutput = Get-Date
            while (-not $p.HasExited -and (Get-Date) -lt $deadline) {
                Start-Sleep -Milliseconds 250
                $lines = @(Get-Content $stdout -ErrorAction SilentlyContinue)
                if ($lines.Count -gt $seen) { $lastOutput = Get-Date }
                # Each phase prints within ~3 minutes; silence means frames stopped
                # (for example the window was minimised). Such a run is invalid.
                if (((Get-Date) - $lastOutput).TotalMinutes -gt 6) { break }
                for ($i = $seen; $i -lt $lines.Count; $i++) {
                    $l = $lines[$i]
                    Write-Report "run=$run $l"
                    if ($l -like 'CHECKPOINT*') {
                        # The app holds still for a few seconds after a checkpoint.
                        Start-Sleep -Milliseconds 1500
                        Write-Report "run=$run EXTERNAL after=$([regex]::Match($l, 'name=(\S+)').Groups[1].Value) $(Get-Memory $p.Id)"
                    }
                }
                $seen = $lines.Count
            }
            if (-not $p.HasExited) {
                Write-Report "run=$run STALLED windows: $((Get-WindowStates $p.Id) -join '; ')"
                $p.Kill(); Write-Report "run=$run KILLED after timeout"
            }
            $lines = @(Get-Content $stdout)
            for ($i = $seen; $i -lt $lines.Count; $i++) { Write-Report "run=$run $($lines[$i])" }
            Write-Report "run=$run finished"
        }
    }
}
Write-Report "# report: $report"
