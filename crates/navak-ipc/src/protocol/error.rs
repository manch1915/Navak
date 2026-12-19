//! The error a method call can end with, as it travels over the wire.

use serde::{Deserialize, Serialize};

/// Why the engine kept the embedded browser closed. These codes carry no registry values,
/// file names or page content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreviewBlock {
    /// Windows has overridden the WebView2 startup settings.
    #[serde(rename = "preview_policy")]
    Policy,
    /// A debugging port marker was found in this installation's browser data.
    #[serde(rename = "preview_debug_port")]
    DebugPort,
    /// The data directory or named profile could not be verified.
    #[serde(rename = "preview_profile")]
    Profile,
}

/// Machine-readable class of a failed call.
///
/// Clients branch on the code and show the message. A code added by a newer
/// engine arrives as [`ErrorCode::Other`] instead of failing to parse.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request was malformed or its parameters were invalid.
    BadRequest,
    /// The method is not known to this engine. A subclass of `bad_request`:
    /// a newer client talking to an older engine gets this and can degrade.
    UnknownMethod,
    /// The first request was not `hello`, or `hello` was sent twice.
    HandshakeRequired,
    /// The peers' protocol versions are incompatible; the connection closes.
    UnsupportedVersion,
    /// A line exceeded the frame size limit; the connection closes.
    FrameTooLarge,
    /// The referenced session, project or queue item does not exist.
    NotFound,
    /// The call is valid but clashes with the current state,
    /// e.g. editing a queue item that has already been sent.
    Conflict,
    /// The engine is shutting down and does not take new work.
    Unavailable,
    /// The engine failed for a reason that is not the caller's fault.
    Internal,
    /// The requested data is larger than one answer may carry, e.g. a
    /// picture over the limit of `sessions.image`. Added in protocol 1.5.
    TooLarge,
    /// The file is no longer what the diff showed: take the diff again
    /// before acting on it (`git.apply`). Added in protocol 1.17, like the
    /// codes below.
    Changed,
    /// The action loses the user's work and was asked for without
    /// `confirmed: true`; nothing was done.
    ConfirmationRequired,
    /// The session's folder (or the given one) is not in a git working tree.
    NotARepository,
    /// Git ran and refused, for example a hook rejected a commit; the
    /// message carries git's own words.
    GitFailed,
    /// A limit on how many of something may exist at once is reached, e.g.
    /// terminals per session; nothing was made. Added in protocol 1.19.
    LimitReached,
    /// A preview startup check kept the local page closed (protocol 1.51).
    #[serde(untagged)]
    PreviewBlocked(PreviewBlock),
    /// A code this build does not know, kept verbatim.
    #[serde(untagged)]
    Other(String),
}

/// A failed call: a code to branch on and a message for people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct RpcError {
    /// Class of the failure.
    pub code: ErrorCode,
    /// Human-readable explanation.
    pub message: String,
}

impl RpcError {
    /// An error with the given code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// A [`ErrorCode::BadRequest`] error.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }

    /// A [`ErrorCode::NotFound`] error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    /// A [`ErrorCode::Conflict`] error.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    /// A [`ErrorCode::Internal`] error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }
}
