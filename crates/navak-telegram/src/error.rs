//! Errors of Bot API calls.

use std::time::Duration;

/// A failed Bot API call. Every text inside has been scrubbed of the token and carries no
/// request URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// The connection could not be set up: the request never left, so repeating it is safe.
    #[error("could not connect: {0}")]
    Connect(String),
    /// The connection broke off after it was set up: the request may have been received.
    #[error("network error: {0}")]
    Network(String),
    /// The request did not finish within its timeout; it may have been received.
    #[error("the request timed out")]
    Timeout,
    /// Flood control: the request may be repeated after this pause (`429`).
    #[error("too many requests, retry after {} s", .0.as_secs())]
    RetryAfter(Duration),
    /// Another client is taking updates for this token (`409`), or a webhook is set.
    #[error("another client is taking updates for this bot token")]
    Conflict,
    /// The token was rejected (`401`): revoked or wrong.
    #[error("the bot token was rejected")]
    Unauthorized,
    /// Any other error the Bot API reported.
    #[error("Bot API error {code}: {description}")]
    Api {
        /// `error_code` from the reply, or the HTTP status.
        code: u16,
        /// `description` from the reply, shortened.
        description: String,
    },
    /// The reply could not be read as the expected JSON.
    #[error("unexpected reply: {0}")]
    Decode(String),
    /// The reply was larger than allowed.
    #[error("the reply is larger than {0} bytes")]
    TooLarge(u64),
    /// A file is over the download limit.
    #[error("the file has {size} bytes, over the limit of {limit}")]
    FileTooLarge {
        /// Size announced by Telegram or reached while reading.
        size: u64,
        /// The limit that applied.
        limit: u64,
    },
    /// The file has no download path, or its path is not a plain relative path.
    #[error("the file path was refused")]
    BadFilePath,
    /// The base address was refused.
    #[error("refused address: {0}")]
    Url(String),
    /// The HTTP client could not be built.
    #[error("HTTP client: {0}")]
    Client(String),
    /// A message text was empty.
    #[error("the message text is empty")]
    EmptyText,
}

impl ApiError {
    /// Whether repeating the same request later can succeed (network trouble, timeouts,
    /// flood control, server errors).
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Connect(_) | Self::Network(_) | Self::Timeout | Self::RetryAfter(_) => true,
            Self::Api { code, .. } => *code >= 500,
            _ => false,
        }
    }

    /// Whether the request surely took no effect (no connection, or a server error reply),
    /// so repeating even a non-idempotent call such as `sendMessage` cannot duplicate it.
    pub fn surely_not_applied(&self) -> bool {
        match self {
            Self::Connect(_) => true,
            Self::Api { code, .. } => *code >= 500,
            _ => false,
        }
    }
}
