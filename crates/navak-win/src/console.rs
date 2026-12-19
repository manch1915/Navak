//! Typing into the console without the characters appearing on screen, for
//! secrets such as API tokens.

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
};

use crate::Error;

/// Echo of the console input is off while this lives; dropping it restores
/// the previous mode.
#[derive(Debug)]
pub struct EchoOff {
    handle: HANDLE,
    mode: CONSOLE_MODE,
}

/// Turns off the echo of standard input if it is a console.
///
/// Returns `None` when standard input is not a console (a pipe or a file):
/// then nothing is shown anyway.
///
/// # Errors
/// [`Error::Os`] if the console refuses the new mode.
pub fn echo_off() -> Result<Option<EchoOff>, Error> {
    // SAFETY: `GetStdHandle` has no preconditions; it returns the process's
    // standard input handle, or null or `INVALID_HANDLE_VALUE`, checked below.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Ok(None);
    }
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: `handle` is the standard input handle checked above and `mode`
    // is a valid place to write one `CONSOLE_MODE`. Failure means "not a console".
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return Ok(None);
    }
    // SAFETY: `handle` is a console input handle, as `GetConsoleMode` just showed.
    if unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) } == 0 {
        return Err(Error::Os {
            api: "SetConsoleMode",
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(Some(EchoOff { handle, mode }))
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: the handle is the process's standard input console handle,
        // which stays valid for the life of the process; `mode` is the mode it
        // had before.
        unsafe {
            SetConsoleMode(self.handle, self.mode);
        }
    }
}
