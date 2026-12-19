//! Methods a session feed is built from (protocol 1.5): numbered live events
//! with catch-up after a reconnect, transcript pages, and the parts too large
//! for an event (whole tool output, pictures).
//!
//! The rules a client follows are in `docs/ipc.md`, section «Лента сессии».

use navak_core::event::{FeedItem, Truncation};
use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Where a client stands in a session's live stream.
///
/// `seq` numbers the session's events one by one, starting at 1 after every
/// engine start; `epoch` names that engine start, so numbers from an earlier
/// run are never mistaken for current ones.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamPosition {
    /// Identifier of the engine run that numbered the events.
    pub epoch: String,
    /// Number of the last event received; `0` before the first one.
    pub seq: u64,
}

/// Parameters of `events.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeEvents {
    /// The session to receive events of.
    pub session_id: SessionId,
    /// The last event the client has; absent to start from now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<StreamPosition>,
}

/// Result of `events.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resumed {
    /// The newest event of the session when the subscription began: events
    /// up to it were sent before this answer (those after `after`, unless
    /// `gap`), every later one follows.
    pub position: StreamPosition,
    /// Events sent again before this answer.
    pub replayed: u32,
    /// The engine no longer holds every event after `after` (too old, an
    /// earlier engine run, or a number it never issued): read the transcript
    /// again, as on first opening.
    pub gap: bool,
}

/// Items a transcript page holds unless asked otherwise.
pub const DEFAULT_TRANSCRIPT_LIMIT: u32 = 200;
/// Most items a transcript page holds.
pub const MAX_TRANSCRIPT_LIMIT: u32 = 1000;

fn default_transcript_limit() -> u32 {
    DEFAULT_TRANSCRIPT_LIMIT
}

/// Parameters of `sessions.transcript`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptQuery {
    /// The session.
    pub id: SessionId,
    /// `next_cursor` of the previous page; absent for the newest page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Items wanted; up to [`MAX_TRANSCRIPT_LIMIT`].
    #[serde(default = "default_transcript_limit")]
    pub limit: u32,
}

/// Result of `sessions.transcript`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptPage {
    /// Items oldest first.
    pub items: Vec<FeedItem>,
    /// Pass it as `before` for the older page; absent at the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// For the newest page: the live-stream position the page covers. Every
    /// finished item numbered up to it is in the page; continue with
    /// `events.resume` after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<StreamPosition>,
}

/// Parameters of `sessions.tool_output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputQuery {
    /// The session.
    pub id: SessionId,
    /// The tool call.
    pub tool_use_id: String,
}

/// Longest tool output `sessions.tool_output` returns, in bytes; longer
/// output keeps its start and end like an event does, with this budget.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Result of `sessions.tool_output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// The tool call.
    pub tool_use_id: String,
    /// The whole text output, or its start and end beyond
    /// [`MAX_TOOL_OUTPUT_BYTES`].
    pub content: String,
    /// Whether the tool reported a failure.
    pub is_error: bool,
    /// Present when even this answer is shortened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncation>,
}

/// Parameters of `sessions.image`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageQuery {
    /// The session.
    pub id: SessionId,
    /// [`navak_core::event::ImageRef::id`].
    pub image_id: String,
    /// Answer with a file on the engine's disk ([`ImageFile`]) instead of the
    /// bytes ([`ImageData`]). Added in protocol 1.10; an older engine skips
    /// the field and sends the bytes, so a client checks the version first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_file: bool,
}

/// Largest picture `sessions.image` returns, decoded. Its base64 form (a
/// third larger) still fits one 8 MiB frame; larger pictures are refused
/// with `too_large`.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// Result of `sessions.image`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageData {
    /// The picture.
    pub image_id: String,
    /// MIME type.
    pub media_type: String,
    /// The bytes, base64-encoded.
    pub data: String,
}

/// Result of `sessions.image` with `as_file` (protocol 1.10): where the
/// picture lies on the engine's disk. The engine and its local clients run
/// as the same user, so a path is cheaper than the bytes through the pipe.
///
/// The file is the engine's and read-only for the client. A picture from
/// the transcript lives in the engine's picture cache until it is pushed out
/// by newer ones, the session is deleted or the engine starts again; a
/// picture the user attached is the attachment's own file. When the file is
/// gone by the time it is read, the client asks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFile {
    /// The picture.
    pub image_id: String,
    /// MIME type.
    pub media_type: String,
    /// Absolute path of the file holding exactly the picture's bytes.
    pub path: String,
    /// Size of the file in bytes.
    pub bytes: u64,
}
