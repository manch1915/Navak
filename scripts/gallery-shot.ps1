# Takes a picture of one page of the component gallery without the window
# ever reaching the screen or the focus.
#
#   powershell -File scripts\gallery-shot.ps1 [-Page kit] [-Theme dark|light]
#       [-Size 1440x900] [-Out .local\shots] [-Profile debug|release]
#
# Starts navak-gallery.exe with --offscreen (hidden, then shown past the
# desktop's edge as a tool window that never activates), waits for its
# GALLERY_READY line, saves the window with PrintWindow
# (scripts\window-shot.ps1) to <Out>\gallery-<theme>.png cut to the visible
# frame, and stops it. Fails when the foreground window differs before and
# after the run. NAVAK_BIN_DIR points at a folder holding navak-gallery.exe
# instead of target\<Profile>.
param(
    [string]$Page = 'kit',
    [ValidateSet('dark', 'light')][string]$Theme = 'dark',
    [ValidatePattern('^\d+[xX]\d+$')][string]$Size = '1440x900',
    [string]$Out = '',
    [string]$Name = '',
    [ValidateSet('release', 'debug')][string]$Profile = 'debug',
    [int]$TimeoutSeconds = 60
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root '.local\shots' }
elseif (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
$binDir = if ($env:NAVAK_BIN_DIR) { $env:NAVAK_BIN_DIR } else { Join-Path $root "target\$Profile" }
$exe = Join-Path $binDir 'navak-gallery.exe'
if (-not (Test-Path $exe)) { throw "no $exe; build it first: cargo build -j 1 -p navak-app --bin navak-gallery" }

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NavakGalleryFront {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attr, out RECT rect, int size);
}
'@

$work = Join-Path ([IO.Path]::GetTempPath()) "navak-gallery-shot-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$stdout = Join-Path $work 'out.txt'
$stderr = Join-Path $work 'err.txt'
if (-not $Name) { $Name = "gallery-$Theme" }
$file = Join-Path $Out "$Name.png"
$app = $null
$frontBefore = [NavakGalleryFront]::GetForegroundWindow()
try {
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden `
        -ArgumentList '--offscreen', '--no-focus', "--theme=$Theme", "--page=$Page", "--size=$Size" `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    $null = $app.Handle
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while (-not ((Test-Path $stdout) -and (Select-String -Path $stdout -SimpleMatch 'GALLERY_READY' -Quiet))) {
        if ($app.HasExited) {
            $err = if (Test-Path $stderr) { (Get-Content $stderr -Raw -Encoding UTF8) } else { '' }
            throw "navak-gallery exited with $($app.ExitCode) before it was ready: $err"
        }
        if ((Get-Date) -gt $deadline) { throw "navak-gallery printed no GALLERY_READY within $TimeoutSeconds s" }
        Start-Sleep -Milliseconds 50
    }
    $app.Refresh()
    $raw = Join-Path $work 'raw.png'
    $null = & (Join-Path $PSScriptRoot 'window-shot.ps1') -ProcessId $app.Id -Out $raw
    $handle = (Get-Process -Id $app.Id).MainWindowHandle
    $outer = New-Object NavakGalleryFront+RECT
    $frame = New-Object NavakGalleryFront+RECT
    [void][NavakGalleryFront]::GetWindowRect($handle, [ref]$outer)
    $hr = [NavakGalleryFront]::DwmGetWindowAttribute($handle, 9, [ref]$frame, 16)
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
$frontAfter = [NavakGalleryFront]::GetForegroundWindow()
if ($frontAfter -ne $frontBefore) {
    throw "the foreground window changed during the run: $frontBefore -> $frontAfter"
}
"front unchanged ($frontBefore)"
