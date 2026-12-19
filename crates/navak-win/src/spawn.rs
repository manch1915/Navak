//! Starting child processes without a console window.
//!
//! The engine and the window have no console. A console program they start
//! (`claude`, `git`, `cmd`, an MCP server, a test helper) then gets a new
//! console of its own, with a visible window that flashes on the user's
//! screen, unless it is created with [`CREATE_NO_WINDOW`]. Every child of
//! Navak is started through [`command`] or [`NoWindow`], and a test checks
//! that no `Command::new` goes around them.

use std::ffi::OsStr;
use std::os::windows::process::CommandExt as _;
use std::process::Command;

use crate::CREATE_NO_WINDOW;

/// Creation flags for a child without a console window, plus `extra` (for
/// example [`crate::CREATE_SUSPENDED`] or `CREATE_NEW_PROCESS_GROUP`).
/// `Command::creation_flags` replaces earlier flags, so a caller that needs
/// more flags passes them all through this.
pub const fn no_window_flags(extra: u32) -> u32 {
    CREATE_NO_WINDOW | extra
}

/// The machine's registered Program Files folder, independent of the calling process's environment.
pub fn program_files() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the folder ID is valid. Windows returns an owned, NUL-terminated UTF-16 string.
    let path =
        unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) }.ok()?;
    // SAFETY: the string stays allocated until it has been copied into the owned path.
    let owned = unsafe { std::ffi::OsString::from_wide(path.as_wide()) };
    // SAFETY: this is the task-allocator buffer returned by SHGetKnownFolderPath above.
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    Some(owned.into())
}

/// A [`Command`] for `program` that opens no console window. For
/// `tokio::process::Command`, convert it with `From`.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.no_window();
    command
}

/// `CREATE_NEW_CONSOLE`: the child gets a console window of its own.
pub const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// A [`Command`] for `program` in a console window of its own that the user sees and
/// types in: only for a program the user drives himself (an agent CLI's own sign-in),
/// never for a child Navak talks to or reads.
pub fn visible_console(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NEW_CONSOLE);
    command
}

/// Makes a [`Command`] start its child without a console window.
pub trait NoWindow {
    /// No console window; replaces any creation flags set before.
    fn no_window(&mut self) -> &mut Self;

    /// No console window, together with the creation flags `extra`.
    fn no_window_with(&mut self, extra: u32) -> &mut Self;
}

impl NoWindow for Command {
    fn no_window(&mut self) -> &mut Self {
        self.no_window_with(0)
    }

    fn no_window_with(&mut self, extra: u32) -> &mut Self {
        self.creation_flags(no_window_flags(extra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_flags_should_keep_the_no_window_flag() {
        assert_eq!(
            no_window_flags(crate::CREATE_SUSPENDED),
            CREATE_NO_WINDOW | crate::CREATE_SUSPENDED
        );
    }
}
