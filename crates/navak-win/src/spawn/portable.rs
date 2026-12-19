//! Process construction on platforms without Windows console creation flags.
#![cfg(not(windows))]

use std::ffi::OsStr;
use std::process::Command;

/// Prepare a child with the platform defaults for its standard streams and process group.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    Command::new(program)
}
