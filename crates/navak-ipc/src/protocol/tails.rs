//! The engine's remaining v1 methods, added in protocol 1.40: a shared resources timer
//! (`resources.subscribe`), the compatibility check after an agent CLI update
//! (`compat.*`), pull requests through `gh` (`gh.*`) and the owner's own writes into
//! Codex's `config.toml` (`codex.config.write`).
//!
//! Nothing here leaves the machine on its own: `gh.pr_create` and `gh.push` only put the
//! command in the outbox, where it waits for the owner's approval like any other outward
//! action.

use navak_core::model::{SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Parameters of `resources.subscribe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcesSubscribe {
    /// How often the connection wants a snapshot, in milliseconds. The engine keeps one
    /// timer for every subscriber and ticks at the shortest interval asked, never more
    /// often than [`MIN_RESOURCES_INTERVAL_MS`]. Absent: [`DEFAULT_RESOURCES_INTERVAL_MS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u32>,
}

/// The interval of `resources.subscribe` when none is asked.
pub const DEFAULT_RESOURCES_INTERVAL_MS: u32 = 2_000;

/// The shortest interval `resources.subscribe` takes; a shorter one is raised to it.
pub const MIN_RESOURCES_INTERVAL_MS: u32 = 500;

/// The result of the last compatibility check of an agent CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatStatus {
    /// Whether a check command is set (`[schedule] compat_command`). Without one the
    /// engine only notes the CLI's version.
    pub configured: bool,
    /// The CLI version the engine sees now; absent when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    /// The last check that ran; absent before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<CompatRun>,
    /// A check runs now.
    #[serde(default)]
    pub running: bool,
}

/// One run of the compatibility check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatRun {
    /// The CLI version it checked.
    pub cli_version: String,
    /// Whether the command ended with exit code 0.
    pub passed: bool,
    /// The exit code; absent when the command could not start or ran out of time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// When it started (Unix ms).
    pub started_at: Timestamp,
    /// How long it took, in milliseconds.
    pub took_ms: u64,
    /// The last lines of its output, cut to a few kilobytes.
    #[serde(default)]
    pub output_tail: String,
}

/// Parameters of `gh.pr_view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhPrView {
    /// The session whose folder the repository is in.
    pub session_id: SessionId,
    /// The pull request; absent: the one of the folder's current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

/// A pull request as `gh pr view` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhPr {
    /// Its number.
    pub number: u32,
    /// Its title.
    pub title: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    /// Its address.
    pub url: String,
    /// The branch it brings.
    #[serde(default)]
    pub head: String,
    /// The branch it goes into.
    #[serde(default)]
    pub base: String,
    /// A draft.
    #[serde(default)]
    pub draft: bool,
}

/// Parameters of `gh.pr_create`: the pull request is only put in the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhPrCreate {
    /// The session whose folder the repository is in.
    pub session_id: SessionId,
    /// The title.
    pub title: String,
    /// The description.
    #[serde(default)]
    pub body: String,
    /// The branch it goes into; absent: the repository's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Open it as a draft.
    #[serde(default)]
    pub draft: bool,
    /// The title was taken from a commit message rather than typed by the owner: the outbox
    /// shows it as not the owner's words. Added in protocol 1.41.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_from_commit: bool,
}

/// Parameters of `gh.push`: the push is only put in the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhPush {
    /// The session whose folder the repository is in.
    pub session_id: SessionId,
    /// The remote; absent: `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// The branch; absent: the folder's current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// How one edit of Codex's configuration merges with what is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexMerge {
    /// The value replaces what the key held.
    Replace,
    /// A table value is merged into the table the key held.
    Upsert,
}

/// One edit of Codex's `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexConfigEdit {
    /// The dotted key, e.g. `model` or `mcp_servers.docs`.
    pub key_path: String,
    /// The new value, as JSON.
    pub value: serde_json::Value,
    /// How it merges.
    pub merge: CodexMerge,
}

/// Parameters of `codex.config.write`: the owner's own request to change Codex's user
/// configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexConfigWrite {
    /// The edits, applied together.
    pub edits: Vec<CodexConfigEdit>,
}

/// The result of `codex.config.write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexConfigWritten {
    /// The file Codex wrote.
    pub file: String,
    /// The file's version after the write, as Codex counts it.
    pub version: String,
    /// The copy of the file as it was before the write; absent when there was no file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    /// A layer above the user's (a project, a managed one) still sets one of the keys.
    #[serde(default)]
    pub overridden: bool,
}
