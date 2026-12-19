//! `rules.*`: the tool rules the engine applies to both agents, allow / ask / deny with
//! a pattern on the arguments and a scope. Added in protocol 1.27.

use navak_core::model::{AgentKind, SessionId};
use serde::{Deserialize, Serialize};

/// Where a rule comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    /// Shipped with Navak; cannot be changed or deleted.
    Builtin,
    /// Written by the owner.
    Owner,
    /// Saved with "remember" on a request card.
    Remembered,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// One rule as the engine keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleInfo {
    /// The rule's id; absent for a rule of the file without a readable one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `allow`, `ask` or `deny`; absent for a broken rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Where it comes from.
    pub origin: RuleOrigin,
    /// Where it applies, as the owner reads it: `all`, `agent:<name>`, `project:<path>`,
    /// `session:<id>`; absent for a broken rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The rule as a file of its own (`version = 1` and one `[[rule]]`), which
    /// `rules.save` reads back. Empty for built-in rules.
    pub text: String,
    /// Why the rule does not act (it breaks the format, one of its examples fails, its id
    /// repeats); absent for a rule that acts. Never carries a command of the rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Result of `rules.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleList {
    /// Built-in rules first, then the owner's in the order of the file.
    #[serde(default)]
    pub rules: Vec<RuleInfo>,
    /// The owner's file could not be read at all: none of its rules act, and the
    /// engine refuses to change it until it is fixed by hand. Absent when it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_problem: Option<String>,
}

/// Parameters of `rules.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRules {
    /// A rule file (`version = 1` and `[[rule]]` tables). Checked whole, examples
    /// included; a rule whose id exists takes its place.
    pub text: String,
}

/// Result of `rules.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesSaved {
    /// The ids of the saved rules, in the order of the text.
    pub ids: Vec<String>,
}

/// Parameters of `rules.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRule {
    /// The rule.
    pub id: String,
}

/// Parameters of `rules.test`: what would happen to a call, without anything running.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestRule {
    /// The agent whose call it is.
    pub agent: AgentKind,
    /// The tool as the agent names it: `Bash`, `PowerShell`, `commandExecution`, `Write`,
    /// `mcp__server__tool`, ...
    pub tool: String,
    /// The tool's input, as the agent would send it (`{"command": "git push"}`).
    pub input: serde_json::Value,
    /// The session, for its folder and for rules scoped to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The project folder when no session is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// `ru` or `en` for the explanation; English otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
}

/// What happens to a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOutcome {
    /// Runs without asking (once, for what the agent asks about).
    Allow,
    /// Waits for the owner, allowed at most once.
    Ask,
    /// Shown as the agent asks, as without rules.
    Show,
    /// Goes to the Outbox and waits for a person there.
    Outbox,
    /// Refused.
    Deny,
    /// An outcome this build does not know.
    #[serde(other)]
    Other,
}

/// Result of `rules.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleTestResult {
    /// What happens.
    pub outcome: RuleOutcome,
    /// The rule it rests on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The class the outbox's classifier gives a command or an MCP call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Why, for the owner.
    pub explanation: String,
}

/// Where "remember" on a request card keeps its rule. Added in protocol 1.27.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberScope {
    /// The request's session only.
    Session,
    /// Every session in the request's project folder.
    Project,
}
