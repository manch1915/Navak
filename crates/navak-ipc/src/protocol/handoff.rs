//! Handing a session over to another agent: `sessions.handoff`. Added in protocol 1.18.
//!
//! Two steps. The first (`mode: preview`, the default) builds a summary of the session and
//! returns it; nothing is created. The client shows it, the user may edit it, and the second
//! step (`mode: create`) makes a new session of the other agent in the same folder, with
//! `handoff_from` naming the old one, and queues the confirmed text as its first message.

use navak_core::model::{AgentKind, QueueItem, Session, SessionId};
use navak_core::provider::ProviderId;
use serde::{Deserialize, Serialize};

/// Longest summary the engine builds, in bytes of UTF-8.
pub const MAX_HANDOFF_SUMMARY_BYTES: usize = 32 * 1024;
/// Longest text the second step accepts, in bytes: the summary may grow while edited.
pub const MAX_HANDOFF_TEXT_BYTES: usize = 64 * 1024;

/// Which step of `sessions.handoff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// Build the summary and return it; create nothing.
    #[default]
    Preview,
    /// Create the new session with the confirmed `text`.
    Create,
}

/// Parameters of `sessions.handoff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSession {
    /// The session to hand over.
    pub id: SessionId,
    /// The agent of the new session.
    pub to_agent: AgentKind,
    /// The step; absent: [`HandoffMode::Preview`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<HandoffMode>,
    /// `create`: the summary as the user confirmed it, possibly edited; at most
    /// [`MAX_HANDOFF_TEXT_BYTES`]. `preview`: optional, a text to check for values that
    /// look like secrets ([`HandoffPreview::secret_like`]); the summary is built anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `create` only: the client's own id of this handoff (1 to 64 letters, digits, `-`
    /// and `_`, not shaped like a key or token; a UUID fits). A repeat with the same id,
    /// agent and text creates nothing and returns the session made the first time, also
    /// long after; with another agent or text it is refused with `conflict`, and after
    /// that session was deleted with `not_found`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// The provider of the new session; its runtime must be `to_agent`. Absent: the
    /// custom provider of the session handed over when it has one (refused with
    /// `bad_request` when that provider is gone or does not run `to_agent`; nothing goes
    /// to the agent's own sign-in in silence), otherwise the built-in provider of
    /// `to_agent`. To leave a custom provider, name the built-in one. Added in protocol
    /// 1.33: an older engine ignores it and would hand over to the built-in provider, so
    /// a client checks the version first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_provider: Option<ProviderId>,
}

/// Result of `sessions.handoff` with `mode: preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPreview {
    /// The session to hand over.
    pub from: SessionId,
    /// The agent of the new session.
    pub to_agent: AgentKind,
    /// The summary, ready to send as the first message.
    pub text: String,
    /// Parts were cut to keep the summary within [`MAX_HANDOFF_SUMMARY_BYTES`].
    #[serde(default)]
    pub truncated: bool,
    /// How many values that looked like secrets were replaced with `[redacted]`.
    #[serde(default)]
    pub redacted: u32,
    /// Where the old agent keeps the whole conversation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_path: Option<String>,
    /// Something in the text looks like a secret: in the summary it was masked; with
    /// `text` given, that text holds such a value as written. Lets the client warn before
    /// the text is sent. Absent (`false`) from engines before it was added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret_like: bool,
    /// The provider of the new session, on the wire `to_provider`: the one named in the
    /// request, or the custom provider the session goes on with. Absent: the built-in
    /// provider of `to_agent`. Added in protocol 1.33.
    #[serde(
        rename = "to_provider",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<ProviderId>,
}

/// Result of `sessions.handoff` with `mode: create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffDone {
    /// The new session; its `handoff_from` names the old one.
    pub session: Session,
    /// The first message, queued.
    pub item: QueueItem,
    /// This was a repeat of an operation already done: nothing new was created.
    #[serde(default)]
    pub already_done: bool,
    /// The confirmed text holds a value that looks like a secret; it went to the new
    /// agent as the user confirmed it. Absent (`false`) from engines before it was added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret_like: bool,
}
