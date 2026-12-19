//! The engine supplies a conversation only for the session selected for this invocation.
use serde::{Deserialize, Serialize};

/// Largest masked JSON page the engine can return to one guest.
pub const MAX_FEED_BYTES: usize = 32 * 1024;
/// JSON framing can expand each source byte to a six-byte escape.
pub const FEED_FRAME_BYTES: usize = 6 * MAX_FEED_BYTES + 256;

/// Result of a session read on the private host channel.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum FeedAnswer {
    /// A bounded JSON page containing masked, top-level chat messages.
    Page {
        /// Serialized conversation page.
        json: String,
    },
    /// The selected session, installation or current policy does not permit this read.
    Denied,
    /// The conversation exceeds the guest response limit.
    Limit,
    /// The source cannot be read at present.
    Unavailable,
}

/// Callback available to signed components with reviewed session-read access.
pub trait SessionFeed: std::fmt::Debug + Send + Sync {
    /// Reads a single page from the invocation's selected session.
    fn read(&self, session: &str) -> FeedAnswer;
}
