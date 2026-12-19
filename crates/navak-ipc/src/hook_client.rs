//! The `PreToolUse` hook command of a session's agent: what runs between the agent
//! deciding to run a command and the command running.
//!
//! The agent (Claude Code or Codex) starts the hook with the call on stdin as JSON
//! (`tool_name`, `tool_input`, `tool_use_id`, `permission_mode`, ...). The hook asks the
//! engine with `hook.check` and answers the agent the way both agents read:
//!
//! - no decision: exit 0 with nothing on stdout;
//! - ask or refuse: exit 0 with `hookSpecificOutput.permissionDecision` on stdout;
//! - anything that went wrong (no token, unreadable input, the engine not running or
//!   not answering in time, an answer it does not know): exit 2 with the reason on
//!   stderr, which both agents read as "blocked". The agent is also started with the
//!   hook's `onFailure: "block"`, so a hook that cannot even start blocks as well.
//!
//! The command never reaches stderr or stdout: only the engine's own texts do.

use std::time::Duration;

use serde_json::{Value, json};

use crate::client::{Client, ClientConfig};
use crate::protocol::hook::{HookCheck, HookDecision, HookVerdict};

/// Largest hook input read. Claude Code and Codex send one tool call; a command over the
/// outbox's 256 KiB limit cannot be held anyway, so this only bounds memory.
pub const MAX_HOOK_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// How long the hook waits for the engine, connecting included. The agent's own timeout
/// for the hook is longer, so the hook always answers first.
pub const HOOK_WAIT: Duration = Duration::from_secs(20);

/// Longest hook ticket file read; a token is 64 characters.
const MAX_TICKET_BYTES: u64 = 256;

/// The session's hook token: the one in the environment ([`crate::HOOK_TOKEN_ENV`]), or,
/// when the agent cleared that, the one in the file the engine named
/// ([`crate::HOOK_TICKET_ENV`]). `None` when neither gives a token of letters and digits;
/// the hook then refuses the command ([`pre_tool_use`]), so a token that cannot be found
/// never lets a command through unchecked.
pub fn session_token(
    env_token: Option<String>,
    ticket: Option<std::ffi::OsString>,
) -> Option<String> {
    use std::io::Read as _;

    if let Some(token) = env_token.filter(|token| !token.is_empty()) {
        return Some(token);
    }
    let path = ticket.filter(|path| !path.is_empty())?;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_TICKET_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    let token = text.trim();
    let plain = !token.is_empty()
        && text.len() as u64 <= MAX_TICKET_BYTES
        && token.chars().all(|c| c.is_ascii_alphanumeric());
    plain.then(|| token.to_owned())
}

/// What the hook prints and how it exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// What goes to stdout (may be empty).
    pub stdout: String,
    /// What goes to stderr (may be empty).
    pub stderr: String,
    /// The exit code: 0, or 2 for a refusal by failure.
    pub exit_code: u8,
}

impl HookOutcome {
    fn failed(why: &str) -> Self {
        Self {
            stdout: String::new(),
            stderr: format!(
                "Navak could not check this command, so it did not run ({why}). Do not try to \
                 run it another way; tell the user."
            ),
            exit_code: 2,
        }
    }

    fn from_verdict(verdict: &HookVerdict) -> Self {
        let decision = match verdict.decision {
            HookDecision::Pass => {
                return Self {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                };
            }
            HookDecision::Ask => "ask",
            HookDecision::Deny => "deny",
            HookDecision::Other => return Self::failed("the engine gave an unknown answer"),
        };
        let reason = verdict
            .reason
            .clone()
            .filter(|reason| !reason.trim().is_empty())
            .unwrap_or_else(|| "Navak refused this command.".to_owned());
        let output = json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": decision,
                "permissionDecisionReason": reason,
            }
        });
        Self {
            stdout: output.to_string(),
            stderr: String::new(),
            exit_code: 0,
        }
    }
}

/// Reads the hook's input: the call the agent is about to make.
///
/// # Errors
/// A short reason, never the input itself.
fn read_input(
    input: &[u8],
    token: String,
    session: Option<String>,
) -> Result<HookCheck, &'static str> {
    if input.len() > MAX_HOOK_INPUT_BYTES {
        return Err("the call is too large to check");
    }
    let value: Value = serde_json::from_slice(input).map_err(|_| "the call is not JSON")?;
    let tool_name = value
        .get("tool_name")
        .and_then(Value::as_str)
        .ok_or("the call names no tool")?
        .to_owned();
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    Ok(HookCheck {
        token,
        tool_name,
        tool_input: value.get("tool_input").cloned().unwrap_or(Value::Null),
        tool_use_id: text("tool_use_id"),
        permission_mode: text("permission_mode"),
        session_id: session
            .filter(|session| !session.is_empty())
            .map(navak_core::model::SessionId),
    })
}

/// Runs the hook for one call: `input` is what the agent wrote on the hook's stdin,
/// `token` the session's token, `session` the session the engine named for the process
/// ([`crate::HOOK_SESSION_ENV`]), `pipe` the engine's pipe.
pub async fn pre_tool_use(
    input: &[u8],
    token: Option<String>,
    session: Option<String>,
    pipe: String,
) -> HookOutcome {
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return HookOutcome::failed("the agent was not started by Navak's engine");
    };
    let check = match read_input(input, token, session) {
        Ok(check) => check,
        Err(why) => return HookOutcome::failed(why),
    };
    let mut config = ClientConfig::new("navak-hook", env!("CARGO_PKG_VERSION"));
    config.pipe_name = pipe;
    config.connect_timeout = HOOK_WAIT;
    config.call_timeout = HOOK_WAIT;
    let asked = tokio::time::timeout(HOOK_WAIT, async move {
        let client = Client::connect_with(config)
            .await
            .map_err(|_| "Navak's engine is not running or did not answer")?;
        client
            .hook_check(check)
            .await
            .map_err(|_| "Navak's engine refused the check")
    })
    .await;
    match asked {
        Ok(Ok(verdict)) => HookOutcome::from_verdict(&verdict),
        Ok(Err(why)) => HookOutcome::failed(why),
        Err(_) => HookOutcome::failed("Navak's engine did not answer in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_should_come_from_the_environment_first_then_from_the_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let ticket = dir.path().join("hook.ticket");
        std::fs::write(&ticket, "abc123DEF\r\n").unwrap();
        let path = Some(ticket.into_os_string());

        assert_eq!(
            session_token(Some("env".to_owned()), path.clone()).as_deref(),
            Some("env")
        );
        assert_eq!(
            session_token(Some(String::new()), path.clone()).as_deref(),
            Some("abc123DEF")
        );
        assert_eq!(session_token(None, path).as_deref(), Some("abc123DEF"));
    }

    #[test]
    fn a_missing_empty_long_or_strange_ticket_should_give_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            Some(path.into_os_string())
        };

        let cases = [
            Some(dir.path().join("missing").into_os_string()),
            file("empty", "  \n"),
            file("long", &"a".repeat(300)),
            file("spaces", "abc def"),
            file("quote", "abc\"def"),
            Some(std::ffi::OsString::new()),
            None,
        ];

        for case in cases {
            assert_eq!(session_token(None, case.clone()), None, "{case:?}");
        }
    }

    #[tokio::test]
    async fn a_hook_without_a_token_should_refuse_with_exit_2() {
        let outcome =
            pre_tool_use(br#"{"tool_name":"Bash"}"#, None, None, "unused".to_owned()).await;

        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.stdout.is_empty());
        assert!(outcome.stderr.contains("did not run"), "{}", outcome.stderr);
    }

    #[tokio::test]
    async fn unreadable_input_should_refuse_and_not_echo_it() {
        let outcome = pre_tool_use(
            b"git push secret-remote",
            Some("t".to_owned()),
            None,
            "unused".to_owned(),
        )
        .await;

        assert_eq!(outcome.exit_code, 2);
        assert!(!outcome.stderr.contains("secret"), "{}", outcome.stderr);
    }

    #[tokio::test]
    async fn an_engine_that_is_not_running_should_refuse() {
        let outcome = pre_tool_use(
            br#"{"tool_name":"Bash","tool_input":{"command":"git status"}}"#,
            Some("t".to_owned()),
            None,
            r"\\.\pipe\navak-test-hook-no-engine-here".to_owned(),
        )
        .await;

        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.stderr.contains("not running"), "{}", outcome.stderr);
    }

    #[test]
    fn verdicts_should_print_what_both_agents_read() {
        let pass = HookOutcome::from_verdict(&HookVerdict::pass());
        let deny = HookOutcome::from_verdict(&HookVerdict::deny("held"));
        let ask = HookOutcome::from_verdict(&HookVerdict::ask("sure?"));
        let other = HookOutcome::from_verdict(&HookVerdict {
            decision: HookDecision::Other,
            reason: None,
        });

        assert_eq!((pass.exit_code, pass.stdout.as_str()), (0, ""));
        let deny: Value = serde_json::from_str(&deny.stdout).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            deny["hookSpecificOutput"]["permissionDecisionReason"],
            "held"
        );
        assert_eq!(deny["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        let ask: Value = serde_json::from_str(&ask.stdout).unwrap();
        assert_eq!(ask["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(other.exit_code, 2);
    }

    #[test]
    fn the_input_should_keep_the_call_and_its_mode() {
        let check = read_input(
            br#"{"session_id":"s","tool_name":"Bash","tool_input":{"command":"git push"},
                 "tool_use_id":"toolu_1","permission_mode":"bypassPermissions","cwd":"C:\\w"}"#,
            "tok".to_owned(),
            Some("navak-session".to_owned()),
        )
        .unwrap();

        assert_eq!(check.tool_name, "Bash");
        assert_eq!(check.tool_input["command"], "git push");
        assert_eq!(check.tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!(check.permission_mode.as_deref(), Some("bypassPermissions"));
        // The session the engine named, never the agent's own session id of the call.
        assert_eq!(
            check.session_id,
            Some(navak_core::model::SessionId("navak-session".to_owned()))
        );
        assert!(
            !format!("{check:?}").contains("tok"),
            "the token stays out of Debug"
        );
    }
}
