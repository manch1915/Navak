//! Why a session stopped, in the window's language. The engine writes some
//! of its own reasons in English (`last_error`); those are known words and
//! are shown in the window's language. Anything else (what the agent's CLI
//! wrote to stderr) is the CLI's own text and stays as it came.

use navak_core::model::{AGENT_NOT_FOUND_WORDS, SessionState};

use super::strings::SidebarStrings;

/// The engine's words (`navak-sessions`, `actor.rs`: `failure_message`,
/// `KILLED_BY_USER`, `ACTOR_LOST`). A test there would catch a change only
/// in the engine; `the_engine_words_are_shown_in_the_window_language` pins
/// the copies here.
const EXITED: &str = "the agent process exited unexpectedly";
const HUNG: &str = "the agent process stopped responding and was killed";
const KILLED: &str = "the session's processes were killed on request";
const LOST: &str = "the session stopped unexpectedly inside Navak";

/// The row's line for a failed or killed session whose reason the engine
/// wrote itself; `None` for any other line, which is shown as it is.
pub fn localized(s: &SidebarStrings, state: SessionState, line: &str) -> Option<String> {
    if !matches!(state, SessionState::Failed | SessionState::Asleep) {
        return None;
    }
    if let Some(rest) = line.strip_prefix(EXITED) {
        return Some(match exit_code(rest) {
            Some(code) => s.failed_exited.replace("{code}", code),
            None => s.failed_exited_plain.to_owned(),
        });
    }
    if line.starts_with(HUNG) {
        return Some(s.failed_hung.to_owned());
    }
    if line.starts_with(KILLED) {
        return Some(s.slept_killed.to_owned());
    }
    if line.starts_with(LOST) {
        return Some(s.failed_lost.to_owned());
    }
    if line.contains(AGENT_NOT_FOUND_WORDS) {
        return Some(s.failed_not_found.to_owned());
    }
    None
}

/// The number of ` (exit code: 1)`, as Windows writes an exit status.
fn exit_code(rest: &str) -> Option<&str> {
    let code = rest.trim_start().strip_prefix("(exit code: ")?;
    let end = code.find(|c: char| !(c.is_ascii_digit() || c == '-'))?;
    let code = &code[..end];
    (!code.is_empty() && code.len() <= 12).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar::strings::{SIDEBAR_EN, SIDEBAR_RU};

    #[test]
    fn the_engine_words_are_shown_in_the_window_language() {
        let ru = &SIDEBAR_RU;
        assert_eq!(
            localized(
                ru,
                SessionState::Failed,
                "the agent process exited unexpectedly (exit code: 1)"
            )
            .as_deref(),
            Some("Процесс агента неожиданно завершился (код 1)")
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Failed,
                "the agent process exited unexpectedly (signal)"
            )
            .as_deref(),
            Some(ru.failed_exited_plain)
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Failed,
                "the agent process stopped responding and was killed"
            )
            .as_deref(),
            Some(ru.failed_hung)
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Asleep,
                "the session's processes were killed on request; the next message starts it again"
            )
            .as_deref(),
            Some(ru.slept_killed)
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Failed,
                "the session stopped unexpectedly inside Navak (see the engine log); send again to retry"
            )
            .as_deref(),
            Some(ru.failed_lost)
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Failed,
                "claude executable not found; looked in 4 places"
            )
            .as_deref(),
            Some(ru.failed_not_found)
        );
        assert_eq!(
            localized(
                &SIDEBAR_EN,
                SessionState::Failed,
                "the agent process exited unexpectedly (exit code: -1073741510)"
            )
            .as_deref(),
            Some("The agent's process exited unexpectedly (code -1073741510)")
        );
    }

    #[test]
    fn the_cli_own_words_and_other_states_stay_as_they_came() {
        let ru = &SIDEBAR_RU;
        assert_eq!(
            localized(ru, SessionState::Failed, "Error: API key expired"),
            None
        );
        assert_eq!(
            localized(
                ru,
                SessionState::Idle,
                "the agent process exited unexpectedly (exit code: 1)"
            ),
            None,
            "a finished answer that quotes the words is not a failure"
        );
    }
}
