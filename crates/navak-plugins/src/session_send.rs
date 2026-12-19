//! Plain messages submitted by an installed component through its engine.
use serde::{Deserialize, Serialize};

/// Input limit before serializing into the bounded private host frame.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Content-free receipt for a session queue operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendAnswer {
    /// The current grant covered the committed message.
    Queued,
    /// The selected session, caller or current grant did not allow the operation.
    Denied,
    /// The message exceeded the input budget.
    Limit,
    /// The bridge could not confirm a submission. It does not retry the message.
    Unavailable,
}

/// Sends only through the normal engine queue after rechecking the owner selection.
pub trait SessionSender: std::fmt::Debug + Send + Sync {
    /// Submit one text message. The guest receives no session metadata or queue contents.
    fn send(&self, session: &str, text: &str) -> SendAnswer;
}
