//! Questions to the shell about notification-area icons, and the shell's
//! side of an icon's life that tests need to play: forgetting an icon and
//! announcing a new taskbar.
//!
//! `Shell_NotifyIconGetRect` is the obvious "is my icon there" check, but on
//! Windows 10 it fails for an icon that sits in the closed overflow flyout,
//! which is where every new icon lands by default. Asking the shell to modify
//! the icon with nothing to change answers the question in both places.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::UI::Shell::{NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, RegisterWindowMessageW, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW,
};

use crate::Error;

/// Whether the shell has a notification-area icon registered for the window
/// `window` (an `HWND` as an integer) under the id `id`, whether it is shown
/// on the taskbar or kept in the overflow flyout.
///
/// Nothing about the icon changes: the call is a modification with no fields
/// set.
pub fn is_registered(window: isize, id: u32) -> bool {
    let mut data = icon_data(window, id);
    // SAFETY: `data` is a valid `NOTIFYICONDATAW` with `cbSize` set; with no
    // `uFlags` the shell reads only the window and id, which it validates
    // itself (a stale or foreign window just makes the call fail).
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw mut data) != 0 }
}

/// The first id in `ids` under which `window` has an icon registered.
///
/// Libraries that keep the shell id private (`tray-icon` draws it from a
/// counter) are found this way.
pub fn registered_id(window: isize, ids: impl IntoIterator<Item = u32>) -> Option<u32> {
    ids.into_iter().find(|id| is_registered(window, *id))
}

/// Removes the icon `id` of `window` from the notification area, as the shell
/// forgets every icon when `explorer.exe` restarts. Returns whether the shell
/// had it.
pub fn remove(window: isize, id: u32) -> bool {
    let mut data = icon_data(window, id);
    // SAFETY: as in `is_registered`; a delete reads the same two fields.
    unsafe { Shell_NotifyIconW(NIM_DELETE, &raw mut data) != 0 }
}

/// The message the shell broadcasts to every top-level window when a new
/// taskbar appears (after `explorer.exe` restarts), registered under its
/// documented name `TaskbarCreated`.
///
/// # Errors
/// [`Error::Os`] if the message cannot be registered.
pub fn taskbar_created_message() -> Result<u32, Error> {
    let name = wide("TaskbarCreated");
    // SAFETY: `name` is a live NUL-terminated UTF-16 string.
    let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    if message == 0 {
        return Err(Error::last_os_error("RegisterWindowMessageW"));
    }
    Ok(message)
}

/// Sends `TaskbarCreated` to the one window `window`, as the shell would
/// after a restart, and waits up to `timeout_ms` for it to be handled.
///
/// Only this window gets it: the shell's own broadcast would make every
/// program on the desktop re-add its icons.
///
/// # Errors
/// [`Error::Os`] if the message cannot be registered, or the window is gone
/// or did not answer in time.
pub fn send_taskbar_created(window: isize, timeout_ms: u32) -> Result<(), Error> {
    let message = taskbar_created_message()?;
    let mut result = 0usize;
    // SAFETY: the message carries no pointers; `result` is a valid out
    // value. A stale window makes the call fail, which is reported.
    let sent = unsafe {
        SendMessageTimeoutW(
            window as *mut core::ffi::c_void,
            message,
            0,
            0,
            SMTO_ABORTIFHUNG,
            timeout_ms,
            &raw mut result,
        )
    };
    if sent == 0 {
        return Err(Error::last_os_error("SendMessageTimeoutW"));
    }
    Ok(())
}

/// Top-level windows of window class `class` that belong to process `pid`,
/// as `HWND`s in integers.
pub fn windows_of(class: &str, pid: u32) -> Vec<isize> {
    let class = wide(class);
    let mut found = Vec::new();
    let mut after: *mut core::ffi::c_void = std::ptr::null_mut();
    loop {
        // SAFETY: a null parent enumerates top-level windows; `after` is null
        // or a window this loop just received; `class` is a live
        // NUL-terminated UTF-16 string.
        let window = unsafe {
            FindWindowExW(
                std::ptr::null_mut(),
                after,
                class.as_ptr(),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return found;
        }
        let mut owner = 0u32;
        // SAFETY: `window` came from `FindWindowExW`; a window destroyed since
        // makes the call return 0 and leave `owner` at 0.
        unsafe { GetWindowThreadProcessId(window, &raw mut owner) };
        if owner == pid {
            found.push(window as isize);
        }
        after = window;
    }
}

fn icon_data(window: isize, id: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window as *mut core::ffi::c_void,
        uID: id,
        uFlags: 0,
        ..NOTIFYICONDATAW::default()
    }
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .filter(|unit| *unit != 0)
        .chain([0])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_without_an_icon_is_not_registered() {
        assert!(!is_registered(0, 1));
        assert!(!is_registered(0x7fff_0000, 42));
        assert_eq!(registered_id(0, 1..=4), None);
        assert!(!remove(0, 1));
    }

    #[test]
    fn taskbar_created_should_be_one_message_for_everyone() {
        let first = taskbar_created_message().unwrap();
        let again = taskbar_created_message().unwrap();

        // Registered messages live in 0xC000..=0xFFFF.
        assert_eq!(first, again);
        assert!((0xC000..=0xFFFF).contains(&first), "{first:#x}");
    }

    #[test]
    fn a_missing_window_should_not_take_the_message() {
        assert!(send_taskbar_created(0x7fff_0000, 100).is_err());
    }

    #[test]
    fn a_class_nobody_registered_should_have_no_windows() {
        assert!(windows_of("navak-no-such-class", std::process::id()).is_empty());
    }
}
