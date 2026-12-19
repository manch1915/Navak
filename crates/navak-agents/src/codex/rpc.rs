//! The JSON-RPC framing of `codex app-server` on stdio.
//!
//! One JSON object per line, without the `jsonrpc` field (observed on 0.173.0,
//! `tests/fixtures/codex/`). A line is one of four kinds, told apart by which
//! of `id`, `method`, `result` and `error` it has:
//! - an answer to a request of ours: `{"id":…,"result":…}` or `{"id":…,"error":{…}}`;
//! - a notification: `{"method":…,"params":…}`;
//! - a request of the server that waits for our answer: `{"method":…,"id":…,"params":…}`.
//!
//! Lines are read with a size limit ([`read_bounded_line`]): a line longer
//! than the limit is skipped without being kept, and only its first bytes
//! are looked at to tell whom it was meant for ([`HeadFields`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Largest JSON-RPC error message kept, in bytes; the rest is cut.
const MAX_ERROR_MESSAGE_BYTES: usize = 512;

/// Bytes of an over-long line kept to find its `id` and `method`.
pub const HEAD_BYTES: usize = 512;

/// The id of a JSON-RPC request: the server uses numbers for its own
/// requests (`0`, `1`, …); the schema allows strings too.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    /// A numeric id.
    Number(i64),
    /// A string id.
    Text(String),
}

impl std::fmt::Display for RpcId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(number) => write!(f, "{number}"),
            Self::Text(text) => f.write_str(text),
        }
    }
}

/// The `error` object of a failed request, its message cut to a bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    /// JSON-RPC error code, e.g. `-32600`.
    pub code: i64,
    /// The server's explanation.
    pub message: String,
}

/// One line from the server, sorted by kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A successful answer to one of our requests.
    Response {
        /// The id of our request.
        id: RpcId,
        /// The answer.
        result: Value,
    },
    /// A failed answer to one of our requests; `id` is absent when the
    /// server could not tell which request failed.
    Error {
        /// The id of our request, when known.
        id: Option<RpcId>,
        /// What went wrong.
        error: RpcError,
    },
    /// A notification: nothing to answer.
    Notification {
        /// The method, e.g. `item/agentMessage/delta`.
        method: String,
        /// Its parameters; `null` when absent.
        params: Value,
    },
    /// A request of the server that waits for an answer under `id`.
    Request {
        /// The id to answer under.
        id: RpcId,
        /// The method, e.g. `item/commandExecution/requestApproval`.
        method: String,
        /// Its parameters; `null` when absent.
        params: Value,
    },
}

/// Why a line is not a JSON-RPC message.
#[derive(Debug, thiserror::Error)]
pub enum LineError {
    /// Not JSON at all. Only the category is shown: the line is the
    /// agent's text and may hold anything.
    #[error("line is not valid JSON ({0})")]
    Json(&'static str),
    /// JSON, but with neither a `method` nor an `id`, or with fields of the
    /// wrong type.
    #[error("line is not a JSON-RPC message")]
    NotAMessage,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    id: Option<RpcId>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RawError>,
}

#[derive(Deserialize)]
struct RawError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

/// Sorts one line from the server.
///
/// # Errors
/// [`LineError`] when the line is not a JSON-RPC message.
pub fn classify(line: &str) -> Result<Incoming, LineError> {
    let raw: Raw = serde_json::from_str(line.trim_end()).map_err(|err| match err.classify() {
        serde_json::error::Category::Data => LineError::NotAMessage,
        serde_json::error::Category::Eof => LineError::Json("cut short"),
        serde_json::error::Category::Syntax => LineError::Json("syntax error"),
        serde_json::error::Category::Io => LineError::Json("read error"),
    })?;
    match (raw.method, raw.id) {
        (Some(method), Some(id)) => Ok(Incoming::Request {
            id,
            method,
            params: raw.params.unwrap_or(Value::Null),
        }),
        (Some(method), None) => Ok(Incoming::Notification {
            method,
            params: raw.params.unwrap_or(Value::Null),
        }),
        (None, id) => {
            if let Some(error) = raw.error {
                Ok(Incoming::Error {
                    id,
                    error: RpcError {
                        code: error.code,
                        message: navak_core::event::clip(&error.message, MAX_ERROR_MESSAGE_BYTES),
                    },
                })
            } else if let Some(id) = id {
                Ok(Incoming::Response {
                    id,
                    result: raw.result.unwrap_or(Value::Null),
                })
            } else {
                Err(LineError::NotAMessage)
            }
        }
    }
}

/// A request line for the server.
pub fn request_line(
    id: &RpcId,
    method: &str,
    params: Option<&Value>,
) -> serde_json::Result<String> {
    let mut message = serde_json::json!({ "method": method, "id": id });
    if let (Some(params), Some(object)) = (params, message.as_object_mut()) {
        object.insert("params".to_owned(), params.clone());
    }
    serde_json::to_string(&message)
}

/// A notification line for the server.
pub fn notification_line(method: &str, params: Option<&Value>) -> serde_json::Result<String> {
    let mut message = serde_json::json!({ "method": method });
    if let (Some(params), Some(object)) = (params, message.as_object_mut()) {
        object.insert("params".to_owned(), params.clone());
    }
    serde_json::to_string(&message)
}

/// The answer to a request of the server.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// A result object.
    Result(Value),
    /// A JSON-RPC error.
    Error {
        /// Error code.
        code: i64,
        /// Explanation the server logs.
        message: String,
    },
}

/// The line that answers the server's request `id`.
pub fn reply_line(id: &RpcId, reply: &Reply) -> serde_json::Result<String> {
    let message = match reply {
        Reply::Result(result) => serde_json::json!({ "id": id, "result": result }),
        Reply::Error { code, message } => {
            serde_json::json!({ "id": id, "error": { "code": code, "message": message } })
        }
    };
    serde_json::to_string(&message)
}

/// What [`read_bounded_line`] read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineRead {
    /// A whole line is in the buffer (without its newline); the last line
    /// of the stream counts even when it has no newline.
    Line,
    /// The line was longer than the limit and was skipped up to its
    /// newline; the buffer holds only its first [`HEAD_BYTES`] bytes.
    TooLong {
        /// Size of the whole line in bytes.
        bytes: usize,
    },
    /// The stream ended.
    Eof,
}

/// Reads one line into `buf` (cleared first), keeping at most `max` bytes of
/// it in memory: a longer line is consumed to its newline and reported as
/// [`LineRead::TooLong`], so a runaway line cannot grow memory.
///
/// # Errors
/// Read errors of the stream.
pub async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<LineRead> {
    buf.clear();
    let mut total = 0usize;
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if too_long {
                buf.truncate(HEAD_BYTES);
                LineRead::TooLong { bytes: total }
            } else if total == 0 {
                LineRead::Eof
            } else {
                LineRead::Line
            });
        }
        let (chunk, done) = match available.iter().position(|&byte| byte == b'\n') {
            Some(at) => (&available[..at], at + 1),
            None => (available, available.len()),
        };
        let found_newline = done > chunk.len();
        total = total.saturating_add(chunk.len());
        if !too_long {
            if total > max {
                too_long = true;
                let room = HEAD_BYTES.saturating_sub(buf.len());
                buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(done);
        if found_newline {
            if too_long {
                buf.truncate(HEAD_BYTES);
                return Ok(LineRead::TooLong { bytes: total });
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(LineRead::Line);
        }
    }
}

/// The `id` and `method` of a message, read from the start of a line that
/// was too long to parse whole. Codex writes `method` and `id` before
/// `params`, and `id` before `result`, so both are near the start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadFields {
    /// The id, when it appears before the payload.
    pub id: Option<RpcId>,
    /// The method, when it appears before the payload.
    pub method: Option<String>,
    /// Whether the line is an answer (`result` or `error` follows).
    pub is_answer: bool,
}

/// Finds what [`HeadFields`] can tell from the start of a line.
pub fn head_fields(head: &[u8]) -> HeadFields {
    let text = String::from_utf8_lossy(head);
    let payload_at = ["\"params\"", "\"result\"", "\"error\""]
        .iter()
        .filter_map(|key| text.find(key))
        .min()
        .unwrap_or(text.len());
    let before = &text[..payload_at];
    let is_answer =
        text[payload_at..].starts_with("\"result\"") || text[payload_at..].starts_with("\"error\"");
    HeadFields {
        id: field_value(before, "\"id\":").and_then(|value| {
            if let Some(rest) = value.strip_prefix('"') {
                rest.split('"').next().map(|id| RpcId::Text(id.to_owned()))
            } else {
                let digits: String = value
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                digits.parse().ok().map(RpcId::Number)
            }
        }),
        method: field_value(before, "\"method\":").and_then(|value| {
            value
                .strip_prefix('"')
                .and_then(|rest| rest.split('"').next())
                .map(str::to_owned)
        }),
        is_answer,
    }
}

fn field_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.find(key).map(|at| text[at + key.len()..].trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_four_kinds_of_line_should_be_told_apart() {
        assert_eq!(
            classify(r#"{"id":1,"result":{"a":1}}"#).unwrap(),
            Incoming::Response {
                id: RpcId::Number(1),
                result: json!({"a":1})
            }
        );
        assert_eq!(
            classify(r#"{"error":{"code":-32600,"message":"no rollout"},"id":4}"#).unwrap(),
            Incoming::Error {
                id: Some(RpcId::Number(4)),
                error: RpcError {
                    code: -32600,
                    message: "no rollout".into()
                }
            }
        );
        assert_eq!(
            classify(r#"{"method":"turn/started","params":{"x":1}}"#).unwrap(),
            Incoming::Notification {
                method: "turn/started".into(),
                params: json!({"x":1})
            }
        );
        assert_eq!(
            classify(r#"{"method":"item/fileChange/requestApproval","id":"a","params":{}}"#)
                .unwrap(),
            Incoming::Request {
                id: RpcId::Text("a".into()),
                method: "item/fileChange/requestApproval".into(),
                params: json!({})
            }
        );
        assert_eq!(
            classify(r#"{"method":"initialized"}"#).unwrap(),
            Incoming::Notification {
                method: "initialized".into(),
                params: Value::Null
            }
        );
    }

    #[test]
    fn a_line_without_method_or_id_or_cut_short_should_be_refused() {
        assert!(matches!(
            classify(r#"{"result":{}}"#),
            Err(LineError::NotAMessage)
        ));
        assert!(matches!(
            classify(r#"{"method":"turn/sta"#),
            Err(LineError::Json("cut short"))
        ));
        assert!(matches!(classify("[1,2]"), Err(LineError::NotAMessage)));
        assert!(matches!(classify("not json"), Err(LineError::Json(_))));
    }

    #[test]
    fn a_long_error_message_should_be_cut() {
        let line =
            json!({"id": 1, "error": {"code": 1, "message": "x".repeat(10_000)}}).to_string();
        let Incoming::Error { error, .. } = classify(&line).unwrap() else {
            panic!("not an error");
        };
        assert_eq!(error.message.len(), MAX_ERROR_MESSAGE_BYTES);
    }

    /// A written line as a value: the order of keys in the text depends on how
    /// `serde_json` was built, and the CLI does not care about it.
    fn parsed(line: &str) -> Value {
        assert!(!line.contains('\n'), "one message, one line");
        serde_json::from_str(line).unwrap()
    }

    #[test]
    fn written_lines_should_have_the_shapes_codex_takes() {
        assert_eq!(
            parsed(
                &request_line(
                    &RpcId::Number(3),
                    "turn/interrupt",
                    Some(&json!({"threadId":"t"}))
                )
                .unwrap()
            ),
            parsed(r#"{"id":3,"method":"turn/interrupt","params":{"threadId":"t"}}"#)
        );
        assert_eq!(
            parsed(&notification_line("initialized", None).unwrap()),
            parsed(r#"{"method":"initialized"}"#)
        );
        assert_eq!(
            parsed(
                &reply_line(
                    &RpcId::Number(0),
                    &Reply::Result(json!({"decision":"accept"}))
                )
                .unwrap()
            ),
            parsed(r#"{"id":0,"result":{"decision":"accept"}}"#)
        );
        assert_eq!(
            parsed(
                &reply_line(
                    &RpcId::Number(2),
                    &Reply::Error {
                        code: -32601,
                        message: "no".into()
                    }
                )
                .unwrap()
            ),
            parsed(r#"{"error":{"code":-32601,"message":"no"},"id":2}"#)
        );
    }

    async fn read_all(input: &[u8], max: usize) -> Vec<(LineRead, Vec<u8>)> {
        // A tiny buffer, so lines arrive in many pieces.
        let mut reader = tokio::io::BufReader::with_capacity(7, input);
        let mut buf = Vec::new();
        let mut out = Vec::new();
        loop {
            let read = read_bounded_line(&mut reader, &mut buf, max).await.unwrap();
            if read == LineRead::Eof {
                return out;
            }
            out.push((read, buf.clone()));
        }
    }

    #[tokio::test]
    async fn lines_should_be_split_on_newlines_and_lose_a_carriage_return() {
        let lines = read_all(b"{\"a\":1}\r\n{\"b\":2}\n", 100).await;
        assert_eq!(
            lines,
            [
                (LineRead::Line, b"{\"a\":1}".to_vec()),
                (LineRead::Line, b"{\"b\":2}".to_vec())
            ]
        );
    }

    #[tokio::test]
    async fn a_last_line_without_newline_should_still_be_read() {
        let lines = read_all(b"{\"a\":1}\n{\"method\":\"turn/sta", 100).await;
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            (LineRead::Line, b"{\"method\":\"turn/sta".to_vec())
        );
    }

    #[tokio::test]
    async fn an_over_long_line_should_be_skipped_and_the_next_one_read() {
        let long = format!("{{\"id\":7,\"result\":\"{}\"}}", "x".repeat(5_000));
        let input = format!("{long}\n{{\"a\":1}}\n");
        let lines = read_all(input.as_bytes(), 1_000).await;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0, LineRead::TooLong { bytes: long.len() });
        assert!(lines[0].1.len() <= HEAD_BYTES);
        assert_eq!(lines[1], (LineRead::Line, b"{\"a\":1}".to_vec()));
        let head = head_fields(&lines[0].1);
        assert_eq!(head.id, Some(RpcId::Number(7)));
        assert!(head.is_answer);
    }

    #[tokio::test]
    async fn an_over_long_line_should_not_grow_the_buffer_past_the_limit() {
        let input = vec![b'a'; 3_000_000];
        let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, &input[..]);
        let mut buf = Vec::new();
        let read = read_bounded_line(&mut reader, &mut buf, 10_000)
            .await
            .unwrap();
        assert_eq!(read, LineRead::TooLong { bytes: 3_000_000 });
        // The buffer grew at most to the limit plus one chunk, never to the line.
        assert!(buf.capacity() < 10_000 + 64 * 1024, "{}", buf.capacity());
        assert!(buf.len() <= HEAD_BYTES);
    }

    #[test]
    fn the_head_of_a_server_request_should_name_its_id_and_method() {
        let head =
            br#"{"method":"item/commandExecution/requestApproval","id":0,"params":{"command":"#;
        assert_eq!(
            head_fields(head),
            HeadFields {
                id: Some(RpcId::Number(0)),
                method: Some("item/commandExecution/requestApproval".into()),
                is_answer: false
            }
        );
        // An `id` inside the payload is not the message's id.
        let head = br#"{"method":"item/completed","params":{"item":{"id":"exec-1""#;
        assert_eq!(head_fields(head).id, None);
    }
}
