//! `instructions.*`: the agents' instruction files (`CLAUDE.md`, `AGENTS.md`) for the
//! editor. Added in protocol 1.39.
//!
//! The client never names a path: it names the file, and either a session (whose project
//! folder holds the file) or the agent's global folder (`~/.claude` for `CLAUDE.md`,
//! `~/.codex` for `AGENTS.md`). `instructions.write` replaces the file atomically, keeps
//! the previous text as `<name>.bak` beside it, and refuses when the file changed since
//! the fingerprint the client read.

use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Largest instruction file the engine reads or writes, in bytes.
pub const MAX_INSTRUCTIONS_BYTES: usize = 1024 * 1024;

/// Which instruction file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InstructionsFile {
    /// Claude Code's `CLAUDE.md`.
    #[serde(rename = "CLAUDE.md")]
    ClaudeMd,
    /// Codex's `AGENTS.md`.
    #[serde(rename = "AGENTS.md")]
    AgentsMd,
}

impl InstructionsFile {
    /// The file's name on disk.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::ClaudeMd => "CLAUDE.md",
            Self::AgentsMd => "AGENTS.md",
        }
    }
}

/// Where the file is: a session's project folder or the agent's global folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum InstructionsPlace {
    /// The project folder (`cwd`) of a session.
    Project {
        /// The session.
        session_id: SessionId,
    },
    /// The agent's own settings folder.
    Global,
}

/// Parameters of `instructions.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadInstructions {
    /// The file.
    pub file: InstructionsFile,
    /// Where it is.
    #[serde(flatten)]
    pub place: InstructionsPlace,
}

/// Result of `instructions.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionsView {
    /// The file's full path, for display.
    pub path: String,
    /// Whether the file exists; when not, `text` is empty and a write creates it.
    pub exists: bool,
    /// The text.
    #[serde(default)]
    pub text: String,
    /// SHA-256 of the file's bytes, 64 hex digits; empty when the file does not exist.
    #[serde(default)]
    pub fingerprint: String,
}

/// Parameters of `instructions.write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInstructions {
    /// The file.
    pub file: InstructionsFile,
    /// Where it is.
    #[serde(flatten)]
    pub place: InstructionsPlace,
    /// The new text, at most [`MAX_INSTRUCTIONS_BYTES`].
    pub text: String,
    /// The fingerprint the client read (empty: the file did not exist). The write is
    /// refused with `changed` when the file is different now.
    pub base: String,
}

/// Result of `instructions.write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionsWritten {
    /// The file's full path.
    pub path: String,
    /// The fingerprint of the text written.
    pub fingerprint: String,
    /// The copy of the previous text, when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}
