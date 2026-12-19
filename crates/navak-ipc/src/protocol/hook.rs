//! The check an agent's own hook asks for before a command runs. `hook.check`, added in
//! protocol 1.23.
//!
//! Navak starts Claude Code and Codex with a `PreToolUse` hook that runs a short command
//! of Navak before every shell command of the agent, whatever the agent's permission mode
//! and rules say. That command asks the engine over the pipe: an outward command (push,
//! pull request, publish, deploy, message) is put in the outbox and refused, so a mode
//! in which the agent never asks cannot send it either.
//!
//! Only processes of Navak's own sessions may ask: the engine gives each session's agent
//! a token in its environment ([`HOOK_TOKEN_ENV`]) and answers only a known token.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The environment variable that carries a session's hook token to its agent process,
/// and from there to the hook. Never on a command line and never in a log.
pub const HOOK_TOKEN_ENV: &str = "NAVAK_HOOK_TOKEN";

/// The environment variable that names a file holding a session's hook token, for an
/// agent that clears [`HOOK_TOKEN_ENV`] from its hooks' environment (Claude Code on a
/// custom provider strips every variable that looks like a credential). The path is not
/// secret; the file is readable only by the user and lives as long as the agent process.
pub const HOOK_TICKET_ENV: &str = "NAVAK_HOOK_TICKET_FILE";

/// The environment variable that names the session whose process runs the hook, next to
/// [`HOOK_TICKET_ENV`]. Not secret: it binds the token read from the ticket to its
/// session, so a ticket whose file was given another session's token is refused instead
/// of being judged by that other session's project.
pub const HOOK_SESSION_ENV: &str = "NAVAK_HOOK_SESSION";

/// Parameters of `hook.check`: what the agent's hook was given, as the agent wrote it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HookCheck {
    /// The session's hook token ([`HOOK_TOKEN_ENV`]).
    pub token: String,
    /// The tool about to run (`Bash`, `PowerShell`, `Monitor`).
    pub tool_name: String,
    /// The tool's whole input.
    #[serde(default)]
    pub tool_input: Value,
    /// The agent's id of the tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// The permission mode the agent says it runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// The session whose process runs the hook ([`HOOK_SESSION_ENV`]), when the engine
    /// named it. A token given to another session is then refused. Added in protocol 1.33.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<navak_core::model::SessionId>,
}

// The token and the command stay out of logs.
impl std::fmt::Debug for HookCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookCheck")
            .field("tool_name", &self.tool_name)
            .field("permission_mode", &self.permission_mode)
            .finish_non_exhaustive()
    }
}

/// What the hook tells the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookDecision {
    /// No decision: the agent's own permission flow goes on (a request may come next).
    Pass,
    /// The agent must ask the user (Claude Code only).
    Ask,
    /// The call does not run; the agent reads [`HookVerdict::reason`].
    Deny,
    /// A decision of a newer engine. A hook refuses it.
    #[serde(other)]
    Other,
}

/// Result of `hook.check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookVerdict {
    /// The decision.
    pub decision: HookDecision,
    /// What the agent reads: why it was refused, or what to ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl HookVerdict {
    /// No decision.
    pub fn pass() -> Self {
        Self {
            decision: HookDecision::Pass,
            reason: None,
        }
    }

    /// Ask the user, telling them `reason`.
    pub fn ask(reason: impl Into<String>) -> Self {
        Self {
            decision: HookDecision::Ask,
            reason: Some(reason.into()),
        }
    }

    /// Refuse, telling the agent `reason`.
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            decision: HookDecision::Deny,
            reason: Some(reason.into()),
        }
    }
}
