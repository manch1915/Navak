#![cfg(not(windows))]

use std::process::Command;

pub(super) fn command(program: &str) -> Command {
    Command::new(program)
}
