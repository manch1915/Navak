//! A local stand-in for the model APIs that Claude Code and Codex talk to.
//!
//! [`FakeLlm`] listens on `127.0.0.1` and answers:
//! - Anthropic Messages: `POST /v1/messages` (a server-sent event stream or one JSON
//!   message), `POST /v1/messages/count_tokens`, `GET /v1/models`;
//! - OpenAI Responses: `POST /responses` and `POST /v1/responses` (an event stream or
//!   one JSON response), `GET /models`.
//!
//! The model follows a fixed script. When the request offers the configured tool and
//! [`Options::command`] is set, the reply calls that tool with the command; once the
//! request carries the tool's result, the reply is [`Options::final_text`]; any other
//! request gets [`Options::text`]. Faults ([`Fault`]) replace replies on demand.
//!
//! Every request is logged as a [`RequestRecord`]: path, headers, whether the body
//! arrived whole, whether the expected key came in an authentication header, and whether
//! the key or a watched secret appears anywhere else in the request (a leak towards the
//! model). Bodies are kept only with [`Options::record_bodies`], and every kept text
//! (header values included) has the key and the watched secrets replaced by placeholders.
//!
//! [`RecordingProxy`] is an HTTP proxy that writes down every host a client asks for
//! and tunnels only to loopback addresses.

#![warn(missing_docs)]

mod anthropic;
mod body;
mod openai;
mod proxy;
mod record;
mod server;

pub use proxy::{ProxyOptions, ProxyRecord, RecordingProxy};
pub use record::{KeyCheck, KeyHeader, ReplyKind, RequestRecord};
pub use server::FakeLlm;

/// A failure the server answers with instead of the scripted reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// `401` with an authentication error.
    Unauthorized,
    /// `404` with "model not found".
    ModelNotFound,
    /// `429`, with a `retry-after` header of this many seconds when given.
    RateLimited {
        /// Seconds for the `retry-after` header; no header when `None`.
        retry_after: Option<u32>,
    },
    /// `503`.
    Unavailable,
    /// A `200` stream that stops after its first event, without the final events.
    CutStream,
    /// `302` to this absolute URL.
    Redirect {
        /// The `location` header.
        location: String,
    },
    /// A `200` Anthropic event stream sent one event at a time: `message_start`, then
    /// `events` `ping` events, then `message_stop`, with `pause` before each event after the
    /// first. Every `ping` is padded to at least `pad` bytes. The events are made as they are
    /// sent, so a very long stream costs no memory; [`FakeLlm::streams`] counts how many went
    /// out and whether the client stayed to the end.
    Paced {
        /// Number of `ping` events between the first and the last event.
        events: u64,
        /// Wait before each event after the first.
        pause: std::time::Duration,
        /// Smallest size of a `ping` event, in bytes.
        pad: usize,
    },
    /// An answer given as is: status, headers and body.
    Reply {
        /// The HTTP status.
        status: u16,
        /// Headers, in order.
        headers: Vec<(String, String)>,
        /// The body.
        body: String,
    },
    /// No answer at all: the request is read and the connection is left waiting.
    Hang,
}

/// How the server's paced streams ([`Fault::Paced`]) went, over its whole life.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStats {
    /// Events handed to the connection so far, over all streams.
    pub events_sent: u64,
    /// Streams sent to the end.
    pub finished: u64,
    /// Streams dropped before their end: the client went away or the connection broke.
    pub dropped: u64,
}

/// How a [`FakeLlm`] behaves.
#[derive(Clone)]
pub struct Options {
    /// The key a request must carry (`authorization: Bearer <key>` or
    /// `x-api-key: <key>`). Requests without it get `401`. `None` accepts any request.
    pub key: Option<String>,
    /// The tool the script calls, when the request offers it. Claude Code's shell
    /// tool is `Bash`; for the Responses API the first shell-like tool of the request
    /// is used and this name is ignored.
    pub tool: String,
    /// The command the scripted tool call runs. No tool call when `None`.
    pub command: Option<String>,
    /// The reply to a request that neither calls the tool nor answers its result.
    pub text: String,
    /// The reply after the tool's result came back.
    pub final_text: String,
    /// Model ids the server knows. A request for any other model gets `404`. Empty:
    /// every model is known.
    pub models: Vec<String>,
    /// Secrets to look for in every request, by label. A hit is recorded in
    /// [`RequestRecord::leaked`] and the value is masked in every kept text.
    pub watch: Vec<(String, String)>,
    /// Keep request bodies (masked) in the log.
    pub record_bodies: bool,
    /// Most tool calls the script makes over the server's life; later requests get
    /// plain text, so a client that keeps retrying a tool cannot loop forever.
    pub max_tool_calls: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            key: None,
            tool: "Bash".to_owned(),
            command: None,
            text: "fake reply".to_owned(),
            final_text: "fake done".to_owned(),
            models: Vec::new(),
            watch: Vec::new(),
            record_bodies: false,
            max_tool_calls: 8,
        }
    }
}

// The key and the watched values are secrets: only their presence is shown.
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let watch: Vec<&String> = self.watch.iter().map(|(label, _)| label).collect();
        f.debug_struct("Options")
            .field("key", &self.key.as_ref().map(|_| "<hidden>"))
            .field("tool", &self.tool)
            .field("command", &self.command)
            .field("text", &self.text)
            .field("final_text", &self.final_text)
            .field("models", &self.models)
            .field("watch", &watch)
            .field("record_bodies", &self.record_bodies)
            .field("max_tool_calls", &self.max_tool_calls)
            .finish()
    }
}
