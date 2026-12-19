# Saves a picture of a running window without bringing it to the front.
#
#   powershell -File scripts\window-shot.ps1 -ProcessId <pid> -Out <file.png>
#
# Uses PrintWindow with PW_RENDERFULLCONTENT, which asks the window to draw
# itself into a bitmap; DirectComposition windows (GPUI's) need that flag.
# The window must not be minimised. Nothing gets focus.
param(
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][string]$Out
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakShot {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll", SetLastError=true)] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attribute, out RECT value, int size);
}
'@

$process = Get-Process -Id $ProcessId
$handle = $process.MainWindowHandle
if ($handle -eq [IntPtr]::Zero) { throw "process $ProcessId has no main window" }
# DWM reports physical pixels. GetWindowRect and PrintWindow must use the
# same coordinate space, including when an offscreen window is on a scaled monitor.
$previousContext = [NavakShot]::SetThreadDpiAwarenessContext([IntPtr](-4))
if ($previousContext -eq [IntPtr]::Zero) { throw 'Could not select per-monitor DPI awareness' }
$bitmap = $null
try {
    $rect = New-Object NavakShot+RECT
    if (-not [NavakShot]::GetWindowRect($handle, [ref]$rect)) { throw 'GetWindowRect failed' }
    $width = $rect.Right - $rect.Left
    $height = $rect.Bottom - $rect.Top
    $bitmap = New-Object System.Drawing.Bitmap $width, $height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $hdc = $graphics.GetHdc()
        try {
            if (-not [NavakShot]::PrintWindow($handle, $hdc, 2)) { throw 'PrintWindow failed' }
        } finally { $graphics.ReleaseHdc($hdc) }
    } finally { $graphics.Dispose() }

    # Crop only a contained extended frame. A stale DWM rectangle during a
    # move must not turn into a crop of the middle of the window.
    $frame = New-Object NavakShot+RECT
    if ([NavakShot]::DwmGetWindowAttribute($handle, 9, [ref]$frame, 16) -eq 0 -and
        $frame.Left -ge $rect.Left -and $frame.Top -ge $rect.Top -and
        $frame.Right -le $rect.Right -and $frame.Bottom -le $rect.Bottom) {
        $visibleWidth = $frame.Right - $frame.Left
        $visibleHeight = $frame.Bottom - $frame.Top
        if ($visibleWidth -gt 0 -and $visibleHeight -gt 0 -and ($visibleWidth -lt $width -or $visibleHeight -lt $height)) {
            $area = [System.Drawing.Rectangle]::new($frame.Left - $rect.Left, $frame.Top - $rect.Top, $visibleWidth, $visibleHeight)
            $cropped = $bitmap.Clone($area, $bitmap.PixelFormat)
            $bitmap.Dispose()
            $bitmap = $cropped
        }
    }
    $bitmap.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
    "saved $Out ($($bitmap.Width)x$($bitmap.Height))"
} finally {
    if ($bitmap) { $bitmap.Dispose() }
    [void][NavakShot]::SetThreadDpiAwarenessContext($previousContext)
}
