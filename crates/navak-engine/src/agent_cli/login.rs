//! Whether an agent CLI is signed in, as its own status command says.
//!
//! Only the exit code is read: the command's output names the account, so it is thrown
//! away unread. Nothing the CLI keeps in its configuration folder is ever opened.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use navak_core::agent_home::{CODEX_FILE_CREDENTIALS, config_dir_env};
use navak_core::model::AgentKind;

/// How long a CLI's status command may take before the state is unknown.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// What an agent CLI's status command said about its sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginState {
    /// The command answered "signed in" (exit code 0).
    SignedIn,
    /// The command answered with another exit code.
    SignedOut,
    /// The command could not be run or did not answer in time.
    Unknown,
}

/// Runs the CLI's status command with `home` as its configuration folder (`None`: the
/// user's own) and reads only the exit code: Claude Code documents 0 for signed in
/// and 1 for not; Codex documents 0 for signed in. The text says why the state is
/// [`LoginState::Unknown`]; it never holds the command's output.
pub(crate) async fn login_state(
    exe: &Path,
    agent: AgentKind,
    home: Option<&Path>,
) -> (LoginState, Option<&'static str>) {
    let mut command = navak_win::spawn::command(exe);
    match agent {
        AgentKind::Claude => {
            navak_agents::claude::env::apply_clean_env(&mut command);
            command.args(["auth", "status"]);
        }
        AgentKind::Codex => {
            if home.is_some() {
                command.args(["-c", CODEX_FILE_CREDENTIALS]);
            }
            command.args(["login", "status"]);
        }
        // ACP has no status command: the agent signs in on its own.
        AgentKind::Other(_) => {
            return (
                LoginState::Unknown,
                Some("an ACP agent has no sign-in status to read"),
            );
        }
    }
    if let Some(home) = home {
        command.env(config_dir_env(agent), home);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return (
            LoginState::Unknown,
            Some("the agent's CLI could not be started"),
        );
    };
    match tokio::time::timeout(STATUS_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => (LoginState::SignedIn, None),
        Ok(Ok(_)) => (LoginState::SignedOut, None),
        Ok(Err(_)) => (
            LoginState::Unknown,
            Some("the agent's CLI could not be waited for"),
        ),
        Err(_) => {
            let _ = child.start_kill();
            (
                LoginState::Unknown,
                Some("the agent's CLI did not answer in time"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for `claude auth status`: signed in when `signed-in.fake` is in the
    /// folder `CLAUDE_CONFIG_DIR` names.
    const FAKE_STATUS: &str = "@echo off\r\n\
        if exist \"%CLAUDE_CONFIG_DIR%\\signed-in.fake\" exit /b 0\r\n\
        exit /b 1\r\n";

    #[tokio::test]
    async fn the_state_should_come_from_the_exit_code_in_the_given_folder() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude.cmd");
        std::fs::write(&exe, FAKE_STATUS).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let before = login_state(&exe, AgentKind::Claude, Some(&home)).await;
        std::fs::write(home.join("signed-in.fake"), "").unwrap();
        let after = login_state(&exe, AgentKind::Claude, Some(&home)).await;

        assert_eq!(
            (before, after),
            ((LoginState::SignedOut, None), (LoginState::SignedIn, None))
        );
    }

    #[tokio::test]
    async fn a_cli_that_cannot_start_should_leave_the_state_unknown() {
        let dir = tempfile::tempdir().unwrap();

        let (state, why) =
            login_state(&dir.path().join("missing.exe"), AgentKind::Codex, None).await;

        assert_eq!(state, LoginState::Unknown);
        assert!(why.is_some());
    }
}
