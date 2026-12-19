//! Keeping a check window out of the user's way: no activation, no taskbar
//! button, placed beyond the right and bottom edges of the virtual desktop.
//!
//! Scripted checks and measurements open the real window while the owner
//! works on the same machine. A window that pops up over his work, or steals
//! the focus, stops him working; one parked past the desktop still draws
//! (it is not minimised), so `PrintWindow` can photograph it.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetSystemMetrics, GetWindowLongPtrW, IsWindow, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::Error;

/// Gap between the desktop's edge and the parked window, in pixels.
const MARGIN: i32 = 64;

/// The top-left corner just past the right and bottom edges of the virtual
/// desktop (all monitors together).
pub fn offscreen_origin() -> (i32, i32) {
    // SAFETY: `GetSystemMetrics` has no preconditions; an unknown index
    // returns 0.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (x + w + MARGIN, y + h + MARGIN)
}

/// Turns the window `hwnd`, created hidden, into a tool window that never
/// activates (no taskbar button, no Alt+Tab entry), gives it `width` by
/// `height` device pixels past the desktop's edge and only then shows it,
/// without activating it: it is never on screen, not even for a frame.
/// Focus inside the window still works: only the window as a whole stays in
/// the background.
///
/// # Errors
/// [`Error::Os`] when `hwnd` is not a window or the move is refused.
pub fn park_offscreen(hwnd: isize, width: i32, height: i32) -> Result<(), Error> {
    let hwnd = hwnd as HWND;
    // SAFETY: `IsWindow` accepts any value and only reports whether it names
    // a live window.
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err(Error::Os {
            api: "IsWindow",
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        });
    }
    // SAFETY: `hwnd` is a live window (checked above) owned by this process.
    // It is hidden while restyled (a no-op when it was created hidden), so
    // the taskbar never gives it a button.
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let style = (style & !(WS_EX_APPWINDOW as isize))
            | WS_EX_TOOLWINDOW as isize
            | WS_EX_NOACTIVATE as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
    }
    let (x, y) = offscreen_origin();
    // SAFETY: as above; the flags keep the Z order and the activation.
    let moved = unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            width.max(1),
            height.max(1),
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    };
    // SAFETY: as above; `SW_SHOWNOACTIVATE` shows without activating.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    if moved == 0 {
        return Err(Error::Os {
            api: "SetWindowPos",
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}
