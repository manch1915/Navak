//! The request log.

use serde::Serialize;

/// Which header carried the expected key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyHeader {
    /// `authorization: Bearer <key>`.
    Bearer,
    /// `x-api-key: <key>`.
    XApiKey,
}

/// What the request's authentication headers held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyCheck {
    /// The server expects no key.
    NotChecked,
    /// The expected key, in this header.
    Matched(KeyHeader),
    /// An authentication header with another value.
    Mismatched,
    /// No authentication header at all.
    Missing,
}

/// What the server answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyKind {
    /// A call of the scripted tool.
    ToolCall,
    /// Plain text ([`crate::Options::text`]).
    Text,
    /// The text after the tool's result ([`crate::Options::final_text`]).
    FinalText,
    /// A model list.
    Models,
    /// A token count.
    CountTokens,
    /// An injected fault, by its HTTP status.
    Fault(u16),
    /// A refusal for a missing or wrong key (`401`).
    Unauthorized,
    /// An unknown model (`404`).
    UnknownModel,
    /// An unknown path (`404`).
    NotFound,
}

/// One request the server received.
///
/// Texts here never hold the key or a watched secret: they are masked as `<key>`
/// and `<label>`.
#[derive(Debug, Clone, Serialize)]
pub struct RequestRecord {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The path, with the query (masked like every kept text).
    pub path: String,
    /// Names of the request's headers, lower-cased, in arrival order.
    pub header_names: Vec<String>,
    /// The request's headers, lower-cased names and values in arrival order; values are
    /// masked like every kept text.
    pub headers: Vec<(String, String)>,
    /// What the authentication headers held.
    pub key: KeyCheck,
    /// The key appeared somewhere other than its authentication header: in the URL,
    /// in the body (what the model sees) or in another header.
    pub key_elsewhere: bool,
    /// Labels of watched secrets found anywhere in the request.
    pub leaked: Vec<String>,
    /// The model the request asked for, if any.
    pub model: Option<String>,
    /// Whether the request asked for a stream.
    pub stream: bool,
    /// Names of the tools the request offered.
    pub tools: Vec<String>,
    /// The latest tool result the request carried, masked.
    pub tool_output: Option<String>,
    /// What the server answered.
    pub reply: ReplyKind,
    /// Bytes of request body received.
    pub body_len: u64,
    /// Whether the body arrived whole; `false` when the client broke off while sending it.
    pub body_complete: bool,
    /// The request body, masked; only with [`crate::Options::record_bodies`].
    pub body: Option<String>,
}
