# Takes a picture of one main-screen variant (examples/variant_<name>)
# without it ever reaching the screen or the focus.
#
#   powershell -File scripts\variant-shot.ps1 -Name <name> [-Theme dark|light]
#       [-Size 1440x900] [-Out .local\shots\variants] [-TimeoutSeconds 60]
#       [-Tag <file name without .png, default <name>-<theme>>]
#
# Starts target\debug\examples\variant_<name>.exe off screen (the kit's
# default: hidden, then shown past the desktop's edge as a tool window that
# never activates), waits for its VARIANT_READY line, saves the window with
# PrintWindow (scripts\window-shot.ps1) to <Out>\<name>-<theme>.png, cut to
# the visible frame (without the invisible resize borders, so a little smaller
# than -Size), and stops it. Fails when the foreground window differs before
# and after the run.
# Build first:
#   cargo build -j 1 -p navak-app --example variant_<name>
param(
    [Parameter(Mandatory)][string]$Name,
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [ValidatePattern('^\d+[xX]\d+$')][string]$Size = '1440x900',
    [string]$Out = '',
    [int]$TimeoutSeconds = 60,
    # Optional file name (without .png); default <name>-<theme>.
    [string]$Tag = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots\variants' }
elseif (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
$exe = Join-Path $root "target\debug\examples\variant_$Name.exe"
if (-not (Test-Path $exe)) {
    throw "no $exe; build it first: cargo build -j 1 -p navak-app --example variant_$Name"
}

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakVariantFront {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attr, out RECT rect, int size);
}
'@

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-variant-shot-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$stdout = Join-Path $work 'out.txt'
$stderr = Join-Path $work 'err.txt'
if (-not $Tag) { $Tag = "$Name-$Theme" }
$file = Join-Path $Out "$Tag.png"
$app = $null
$frontBefore = [NavakVariantFront]::GetForegroundWindow()
try {
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden `
        -ArgumentList "--theme=$Theme", "--size=$Size" `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    $null = $app.Handle
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $ready = $false
    while (-not $ready) {
        if ($app.HasExited) {
            $err = if (Test-Path $stderr) { (Get-Content $stderr -Raw -Encoding UTF8) } else { '' }
            throw "variant_$Name exited with $($app.ExitCode) before it was ready: $err"
        }
        if ((Get-Date) -gt $deadline) {
            throw "variant_$Name printed no VARIANT_READY within $TimeoutSeconds s"
        }
        if ((Test-Path $stdout) -and (Select-String -Path $stdout -SimpleMatch 'VARIANT_READY' -Quiet)) {
            $ready = $true
        } else {
            Start-Sleep -Milliseconds 50
        }
    }
    $app.Refresh()
    $raw = Join-Path $work 'raw.png'
    $null = & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $raw
    # PrintWindow draws the window rectangle, which includes the invisible
    # resize borders (black); keep only what DWM shows as the window.
    $handle = (Get-Process -Id $app.Id).MainWindowHandle
    $outer = New-Object NavakVariantFront+RECT
    $frame = New-Object NavakVariantFront+RECT
    [void][NavakVariantFront]::GetWindowRect($handle, [ref]$outer)
    $hr = [NavakVariantFront]::DwmGetWindowAttribute($handle, 9, [ref]$frame, 16)
    if ($hr -ne 0) { $frame = $outer }
    $crop = New-Object System.Drawing.Rectangle `
        ($frame.Left - $outer.Left), ($frame.Top - $outer.Top), `
        ($frame.Right - $frame.Left), ($frame.Bottom - $frame.Top)
    $image = [System.Drawing.Bitmap]::new($raw)
    $cut = $image.Clone($crop, $image.PixelFormat)
    $image.Dispose()
    $cut.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
    "saved $file ($($crop.Width)x$($crop.Height))"
    $cut.Dispose()
} finally {
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Confirm:$false }
    Start-Sleep -Milliseconds 200
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
$frontAfter = [NavakVariantFront]::GetForegroundWindow()
if ($frontAfter -ne $frontBefore) {
    throw "the foreground window changed during the run: $frontBefore -> $frontAfter"
}
"front unchanged ($frontBefore)"
