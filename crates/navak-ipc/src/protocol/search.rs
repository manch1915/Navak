//! Searching the text of past sessions of every agent. `search.*`, added in protocol 1.25.
//!
//! The engine indexes the agents' own history in the background; `search.query` finds
//! places in it, `search.status` says how far indexing got, and `search.rebuild` throws
//! the index away and builds it again. With `[search] enabled = false` the query and the
//! rebuild are refused with `unavailable`, and the status says the search is off.

use navak_core::model::{AgentKind, Timestamp};
use serde::{Deserialize, Serialize};

/// Hits `search.query` returns when the client names no limit.
pub const DEFAULT_SEARCH_LIMIT: u32 = 20;
/// Most hits on one page of `search.query`.
pub const MAX_SEARCH_LIMIT: u32 = 100;
/// Longest search text the engine reads, in characters; the rest is ignored.
pub const MAX_SEARCH_TEXT_CHARS: usize = 1024;

/// Parameters of `search.query`. Every filter is optional and all of them must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    /// What to look for: words (any form of a Russian or English word), `"a phrase"`
    /// and `prefix*`. No other character is syntax, so no text is an error. Empty finds
    /// every place that passes the filters.
    #[serde(default)]
    pub text: String,
    /// Only this project (the session's working folder, exactly as the hit names it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Only sessions of this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    /// Only calls and outputs of this tool (`Bash`, `Edit`, `shell`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Only places at or after this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    /// Only places at or before this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    /// Hits to skip: the start of the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Hits on the page; [`DEFAULT_SEARCH_LIMIT`] when absent, at most
    /// [`MAX_SEARCH_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Who produced the place a hit points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchRole {
    /// A message of the owner.
    User,
    /// A message of the agent.
    Assistant,
    /// A tool call: its name and arguments.
    ToolCall,
    /// What a tool returned (its first 2 KB).
    ToolOutput,
    /// A role this build does not know.
    #[serde(other)]
    Other,
}

/// A matched piece of an excerpt: byte offsets into [`SearchHit::excerpt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHighlight {
    /// First byte of the match.
    pub start: u32,
    /// Byte after the match.
    pub end: u32,
}

/// One found place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    /// The agent whose history it is in.
    pub agent: AgentKind,
    /// The agent's own id of the conversation (the one `sessions.list` carries as the
    /// session's agent session id).
    pub agent_session_id: String,
    /// The session's working folder; empty when the history does not name it.
    pub project: String,
    /// When it was written.
    pub time: Timestamp,
    /// Who wrote it.
    pub role: SearchRole,
    /// The tool, for tool calls and outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Byte offset of the line in the agent's transcript file.
    pub position: u64,
    /// Up to about 200 characters of the text around the matches. Values that look like
    /// secrets are already masked.
    pub excerpt: String,
    /// The matches in `excerpt`; empty for prefix searches.
    #[serde(default)]
    pub highlights: Vec<SearchHighlight>,
    /// The Navak session that wraps this conversation, when Navak knows one. Added in
    /// protocol 1.28.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<navak_core::model::SessionId>,
}

/// Result of `search.query`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    /// Hits over the whole index, not only this page.
    pub total: u64,
    /// This page, best first.
    pub hits: Vec<SearchHit>,
    /// Indexing still runs, so later searches may find more.
    #[serde(default)]
    pub indexing: bool,
}

/// Result of `search.status` and `search.rebuild`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchStatus {
    /// `[search] enabled` in the settings.
    pub enabled: bool,
    /// The index is open (it opens at the first search or a while after the start).
    #[serde(default)]
    pub open: bool,
    /// A pass over the history runs now.
    #[serde(default)]
    pub indexing: bool,
    /// Transcript files in the index.
    #[serde(default)]
    pub files: u64,
    /// Indexed places (messages, tool calls and outputs).
    #[serde(default)]
    pub documents: u64,
    /// When the last pass ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pass_at: Option<Timestamp>,
    /// Why the last pass or opening failed; never holds paths or text of the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
