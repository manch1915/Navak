//! The sign-in of a built-in provider: the agent CLI's own login command in a console
//! window the user sees and finishes himself. Navak only opens the window; it never
//! reads what the CLI prints, nor the sign-in the CLI keeps.
//!
//! The command runs under `cmd /k` from the system folder, so the window stays open
//! after the CLI ends and the user can read how it went. The CLI is found by name on
//! `PATH`, as in the user's own terminal.

use std::path::PathBuf;
use std::process::Command;

use navak_core::model::AgentKind;

/// The agent CLI's own sign-in command: the program and its arguments. `None` for an
/// agent without one (an ACP agent signs in its own way).
pub fn login_command(agent: AgentKind) -> Option<(&'static str, &'static [&'static str])> {
    match agent {
        AgentKind::Claude => Some(("claude", &["auth", "login"])),
        AgentKind::Codex => Some(("codex", &["login"])),
        AgentKind::Other(_) => None,
    }
}

/// The command as the user would type it, for the note when the window cannot open.
pub fn login_text(agent: AgentKind) -> Option<String> {
    let (program, args) = login_command(agent)?;
    let mut text = program.to_owned();
    for arg in args {
        text.push(' ');
        text.push_str(arg);
    }
    Some(text)
}

/// `cmd.exe` of the system folder; never one found by name.
fn cmd() -> PathBuf {
    let system = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    system.join("System32").join("cmd.exe")
}

/// The console that runs `agent`'s sign-in, not started.
pub fn command(agent: AgentKind) -> Option<Command> {
    let (program, args) = login_command(agent)?;
    let mut command = navak_win::spawn::visible_console(cmd());
    command.arg("/k").arg(program).args(args);
    Some(command)
}

/// Opens the console. A window run off screen for a test never opens one.
///
/// # Errors
/// When the agent has no sign-in command, the run is a test run, or the console
/// could not start.
pub fn start(agent: AgentKind) -> Result<(), SignInError> {
    if std::env::var("NAVAK_TEST_OFFSCREEN").ok().as_deref() == Some("1") {
        return Err(SignInError::TestRun);
    }
    let mut command = command(agent).ok_or(SignInError::NoCommand)?;
    // The console belongs to the user; nothing waits on it.
    command.spawn().map(drop).map_err(|_| SignInError::Spawn)
}

/// Why the sign-in console did not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInError {
    /// The agent has no sign-in command.
    NoCommand,
    /// A window run off screen for a test opens no console.
    TestRun,
    /// The console did not start.
    Spawn,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_is_the_clis_own_command_in_a_console_of_its_own() {
        assert_eq!(
            login_text(AgentKind::Claude).as_deref(),
            Some("claude auth login")
        );
        assert_eq!(login_text(AgentKind::Codex).as_deref(), Some("codex login"));
        let other = AgentKind::parse("opencode").expect("an agent id");
        assert!(command(other).is_none());

        let command = command(AgentKind::Codex).expect("a command");
        let program = PathBuf::from(command.get_program());
        assert!(program.is_absolute(), "{program:?}");
        assert!(program.ends_with(r"System32\cmd.exe"), "{program:?}");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["/k", "codex", "login"]);
    }
}
