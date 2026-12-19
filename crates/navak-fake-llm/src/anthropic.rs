//! Anthropic Messages: reading requests and writing replies.
//!
//! The stream follows the documented event flow: `message_start`, then per content
//! block `content_block_start`, `content_block_delta` (`text_delta` or
//! `input_json_delta`) and `content_block_stop`, then `message_delta` with the stop
//! reason and `message_stop`.

use serde_json::{Value, json};

/// What the scripted model says.
pub(crate) enum Reply<'a> {
    /// Text, ending the turn.
    Text(&'a str),
    /// A tool call, ending the turn with `tool_use`.
    Tool {
        id: String,
        name: &'a str,
        input: Value,
    },
}

/// Names of the tools the request offers.
pub(crate) fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The `tool_result` blocks of the messages after the latest assistant message:
/// those answer the previous reply's tool call. An earlier turn's results do not
/// count. Claude Code 2.1.302 follows a tool result with a `system` message, so
/// every role but `assistant` is looked through.
fn trailing_tool_results(request: &Value) -> Vec<&Value> {
    let Some(messages) = request["messages"].as_array() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for message in messages.iter().rev() {
        if message["role"].as_str() == Some("assistant") {
            break;
        }
        if let Some(blocks) = message["content"].as_array() {
            found.extend(
                blocks
                    .iter()
                    .filter(|block| block["type"].as_str() == Some("tool_result")),
            );
        }
    }
    found
}

/// Whether the request carries the result of the previous tool call.
pub(crate) fn answers_tool(request: &Value) -> bool {
    !trailing_tool_results(request).is_empty()
}

/// The text of the latest tool result the request carries.
pub(crate) fn tool_output(request: &Value) -> Option<String> {
    let result = trailing_tool_results(request).into_iter().next()?;
    Some(match &result["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    })
}

/// A Messages API error body.
pub(crate) fn error(kind: &str, message: &str) -> Value {
    json!({ "type": "error", "error": { "type": kind, "message": message } })
}

fn content_block(reply: &Reply<'_>) -> Value {
    match reply {
        Reply::Text(text) => json!({ "type": "text", "text": text }),
        Reply::Tool { id, name, input } => {
            json!({ "type": "tool_use", "id": id, "name": name, "input": input })
        }
    }
}

fn stop_reason(reply: &Reply<'_>) -> &'static str {
    match reply {
        Reply::Text(_) => "end_turn",
        Reply::Tool { .. } => "tool_use",
    }
}

/// The whole message, for a request without `stream`.
pub(crate) fn message(id: &str, model: &str, reply: &Reply<'_>, input_tokens: u64) -> Value {
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [content_block(reply)],
        "stop_reason": stop_reason(reply),
        "stop_sequence": null,
        "usage": { "input_tokens": input_tokens, "output_tokens": 5 },
    })
}

/// The `message_start` event, also the first event of a stream that gets cut.
pub(crate) fn message_start(id: &str, model: &str, input_tokens: u64) -> Value {
    json!({
        "type": "message_start",
        "message": {
            "id": id,
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": { "input_tokens": input_tokens, "output_tokens": 1 },
        },
    })
}

/// The whole event stream of one reply.
pub(crate) fn stream(id: &str, model: &str, reply: &Reply<'_>, input_tokens: u64) -> Vec<Value> {
    let mut events = vec![message_start(id, model, input_tokens)];
    match reply {
        Reply::Text(text) => {
            events.push(json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" },
            }));
            events.push(json!({ "type": "ping" }));
            events.push(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": text },
            }));
        }
        Reply::Tool { id, name, input } => {
            events.push(json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} },
            }));
            events.push(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "" },
            }));
            events.push(json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": input.to_string() },
            }));
        }
    }
    events.push(json!({ "type": "content_block_stop", "index": 0 }));
    events.push(json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason(reply), "stop_sequence": null },
        "usage": { "output_tokens": 5 },
    }));
    events.push(json!({ "type": "message_stop" }));
    events
}

/// Server-sent events with an `event:` line named after each event's `type`.
pub(crate) fn sse(events: &[Value]) -> String {
    let mut out = String::new();
    for event in events {
        let name = event["type"].as_str().unwrap_or("message");
        out.push_str("event: ");
        out.push_str(name);
        out.push_str("\ndata: ");
        out.push_str(&event.to_string());
        out.push_str("\n\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_result_in_an_earlier_turn_does_not_count() {
        let request = json!({ "messages": [
            { "role": "user", "content": "run it" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "t", "name": "Bash", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t", "content": "out" }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "done" }] },
            { "role": "user", "content": "again" },
        ]});
        assert!(!answers_tool(&request));
    }

    #[test]
    fn a_result_followed_by_a_system_message_still_answers_the_tool() {
        let request = json!({ "messages": [
            { "role": "user", "content": "run it" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "t", "name": "Bash", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t", "content": "out" }] },
            { "role": "system", "content": [{ "type": "text", "text": "<tokens left>" }] },
        ]});
        assert!(answers_tool(&request));
    }

    #[test]
    fn a_result_followed_by_a_reminder_message_still_answers_the_tool() {
        let request = json!({ "messages": [
            { "role": "user", "content": "run it" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "t", "name": "Bash", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t", "content": [{ "type": "text", "text": "out" }] }] },
            { "role": "user", "content": [{ "type": "text", "text": "<reminder>" }] },
        ]});
        assert!(answers_tool(&request));
        assert_eq!(tool_output(&request).as_deref(), Some("out"));
    }
}
