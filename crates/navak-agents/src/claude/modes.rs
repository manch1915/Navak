//! Claude Code's permission modes as `modes.list` shows them.

use navak_core::model::{ModeDanger, ModeInfo};

/// Claude Code's permission modes, strictest first: the values of its
/// `--permission-mode` that Navak starts sessions with.
pub fn modes() -> Vec<ModeInfo> {
    [
        (
            "plan",
            "Plans only: reads and asks, changes no files and runs no commands",
            ModeDanger::Safe,
            false,
        ),
        (
            "default",
            "Asks before it edits files or runs a command that is not allowed yet",
            ModeDanger::Safe,
            true,
        ),
        (
            "acceptEdits",
            "Edits files in the working folder without asking; asks before other commands",
            ModeDanger::Elevated,
            false,
        ),
        (
            "auto",
            "Claude Code decides on each action with its own classifier; asks only when unsure",
            ModeDanger::Elevated,
            false,
        ),
        (
            "bypassPermissions",
            "Never asks: edits and runs anything. Only for folders that may be lost",
            ModeDanger::Dangerous,
            false,
        ),
    ]
    .into_iter()
    .map(|(name, description, danger, default)| ModeInfo {
        name: name.to_owned(),
        description: description.to_owned(),
        danger,
        default,
    })
    .collect()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::claude::PermissionMode;

    #[test]
    fn every_listed_mode_should_be_one_the_cli_is_started_with() {
        let started: Vec<_> = [
            PermissionMode::Plan,
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::Auto,
            PermissionMode::BypassPermissions,
        ]
        .into_iter()
        .map(PermissionMode::as_cli_str)
        .collect();

        let listed: Vec<_> = modes().into_iter().map(|m| m.name).collect();

        assert_eq!(listed, started);
    }

    #[test]
    fn the_default_mode_should_be_the_cli_default() {
        let defaults: Vec<_> = modes()
            .into_iter()
            .filter(|m| m.default)
            .map(|m| m.name)
            .collect();

        assert_eq!(defaults, [PermissionMode::default().as_cli_str()]);
    }
}
