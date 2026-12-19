//! OpenAI Responses: reading requests and writing replies.
//!
//! A streamed reply goes `response.created`, `response.in_progress`, then per output
//! item `response.output_item.added`, its deltas (`response.output_text.delta` inside a
//! content part, or `response.function_call_arguments.delta`) and
//! `response.output_item.done`, then `response.completed` with the whole response and
//! its usage. Every event carries a `sequence_number`.

use serde_json::{Value, json};

/// What the scripted model says.
pub(crate) enum Reply<'a> {
    /// A message with this text.
    Text(&'a str),
    /// A function call.
    Call {
        item_id: String,
        call_id: String,
        name: String,
        arguments: String,
    },
}

/// Names of the tools the request offers (`function` tools by name, others by type).
pub(crate) fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().or(tool["type"].as_str()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The shell tool to call and its arguments for `command`, from the tools the
/// request offers. Codex's shell tool has had several names and shapes; the
/// parameters schema tells which one this Codex wants.
pub(crate) fn shell_call(request: &Value, command: &str) -> Option<(String, String)> {
    const NAMES: [&str; 4] = ["shell_command", "shell", "exec_command", "local_shell"];
    let tools = request["tools"].as_array()?;
    let tool = NAMES.iter().find_map(|wanted| {
        tools
            .iter()
            .find(|tool| tool["name"].as_str() == Some(wanted) && tool["type"] == "function")
    })?;
    let name = tool["name"].as_str()?.to_owned();
    let properties = &tool["parameters"]["properties"];
    let arguments = if properties.get("command").is_some() {
        if properties["command"]["type"] == "array" {
            json!({ "command": ["powershell.exe", "-NoProfile", "-Command", command] })
        } else {
            json!({ "command": command })
        }
    } else if properties.get("cmd").is_some() {
        json!({ "cmd": command })
    } else {
        return None;
    };
    Some((name, arguments.to_string()))
}

/// The `function_call_output` items after the latest user message: those answer
/// the previous reply's call.
fn trailing_outputs(request: &Value) -> Vec<&Value> {
    let Some(input) = request["input"].as_array() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for item in input.iter().rev() {
        if item["type"] == "message" && item["role"] == "user" {
            break;
        }
        if item["type"] == "function_call_output" {
            found.push(item);
        }
    }
    found
}

/// Whether the request carries the output of the previous call.
pub(crate) fn answers_tool(request: &Value) -> bool {
    !trailing_outputs(request).is_empty()
}

/// The latest call output the request carries.
pub(crate) fn tool_output(request: &Value) -> Option<String> {
    let item = trailing_outputs(request).into_iter().next()?;
    Some(match &item["output"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    })
}

/// An OpenAI error body.
pub(crate) fn error(kind: &str, code: &str, message: &str) -> Value {
    json!({ "error": { "message": message, "type": kind, "param": null, "code": code } })
}

fn item(reply: &Reply<'_>, message_id: &str, done: bool) -> Value {
    let status = if done { "completed" } else { "in_progress" };
    match reply {
        Reply::Text(text) => json!({
            "id": message_id,
            "type": "message",
            "status": status,
            "role": "assistant",
            "content": if done {
                json!([{ "type": "output_text", "text": text, "annotations": [] }])
            } else {
                json!([])
            },
        }),
        Reply::Call {
            item_id,
            call_id,
            name,
            arguments,
        } => json!({
            "id": item_id,
            "type": "function_call",
            "status": status,
            "call_id": call_id,
            "name": name,
            "arguments": if done { arguments.as_str() } else { "" },
        }),
    }
}

fn response(id: &str, model: &str, output: Vec<Value>, done: bool, input_tokens: u64) -> Value {
    let mut response = json!({
        "id": id,
        "object": "response",
        "created_at": 1_765_000_000,
        "status": if done { "completed" } else { "in_progress" },
        "model": model,
        "output": output,
    });
    if done {
        response["usage"] = json!({
            "input_tokens": input_tokens,
            "input_tokens_details": { "cached_tokens": 0 },
            "output_tokens": 5,
            "output_tokens_details": { "reasoning_tokens": 0 },
            "total_tokens": input_tokens + 5,
        });
    }
    response
}

/// The whole response, for a request without `stream`.
pub(crate) fn whole(
    id: &str,
    message_id: &str,
    model: &str,
    reply: &Reply<'_>,
    input_tokens: u64,
) -> Value {
    response(
        id,
        model,
        vec![item(reply, message_id, true)],
        true,
        input_tokens,
    )
}

/// The `response.created` event, also the first event of a stream that gets cut.
pub(crate) fn created(id: &str, model: &str) -> Value {
    json!({
        "type": "response.created",
        "sequence_number": 0,
        "response": response(id, model, Vec::new(), false, 0),
    })
}

/// The whole event stream of one reply.
pub(crate) fn stream(
    id: &str,
    message_id: &str,
    model: &str,
    reply: &Reply<'_>,
    input_tokens: u64,
) -> Vec<Value> {
    let mut events = vec![
        created(id, model),
        json!({ "type": "response.in_progress", "response": response(id, model, Vec::new(), false, 0) }),
        json!({ "type": "response.output_item.added", "output_index": 0, "item": item(reply, message_id, false) }),
    ];
    match reply {
        Reply::Text(text) => {
            let part = json!({ "type": "output_text", "text": "", "annotations": [] });
            events.push(json!({
                "type": "response.content_part.added",
                "item_id": message_id, "output_index": 0, "content_index": 0, "part": part,
            }));
            events.push(json!({
                "type": "response.output_text.delta",
                "item_id": message_id, "output_index": 0, "content_index": 0, "delta": text,
                "logprobs": [],
            }));
            events.push(json!({
                "type": "response.output_text.done",
                "item_id": message_id, "output_index": 0, "content_index": 0, "text": text,
                "logprobs": [],
            }));
            events.push(json!({
                "type": "response.content_part.done",
                "item_id": message_id, "output_index": 0, "content_index": 0,
                "part": { "type": "output_text", "text": text, "annotations": [] },
            }));
        }
        Reply::Call {
            item_id, arguments, ..
        } => {
            events.push(json!({
                "type": "response.function_call_arguments.delta",
                "item_id": item_id, "output_index": 0, "delta": arguments,
            }));
            events.push(json!({
                "type": "response.function_call_arguments.done",
                "item_id": item_id, "output_index": 0, "arguments": arguments,
            }));
        }
    }
    events.push(json!({
        "type": "response.output_item.done",
        "output_index": 0,
        "item": item(reply, message_id, true),
    }));
    events.push(json!({
        "type": "response.completed",
        "response": response(id, model, vec![item(reply, message_id, true)], true, input_tokens),
    }));
    for (number, event) in events.iter_mut().enumerate() {
        event["sequence_number"] = json!(number);
    }
    events
}

/// Server-sent events named after each event's `type`.
pub(crate) fn sse(events: &[Value]) -> String {
    crate::anthropic::sse(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_command_tool_gets_the_command_as_a_string() {
        let request = json!({ "tools": [{
            "type": "function",
            "name": "shell_command",
            "parameters": { "properties": { "command": { "type": "string" } } },
        }]});
        let (name, arguments) = shell_call(&request, "dir").unwrap();
        assert_eq!(name, "shell_command");
        assert_eq!(arguments, r#"{"command":"dir"}"#);
    }

    #[test]
    fn an_array_command_tool_gets_powershell_argv() {
        let request = json!({ "tools": [{
            "type": "function",
            "name": "shell",
            "parameters": { "properties": { "command": { "type": "array" } } },
        }]});
        let (_, arguments) = shell_call(&request, "dir").unwrap();
        assert!(
            arguments.starts_with(r#"{"command":["powershell.exe""#),
            "{arguments}"
        );
    }

    #[test]
    fn output_after_the_latest_user_message_answers_the_call() {
        let request = json!({ "input": [
            { "type": "message", "role": "user", "content": [] },
            { "type": "function_call", "call_id": "c" },
            { "type": "function_call_output", "call_id": "c", "output": "out" },
        ]});
        assert!(answers_tool(&request));
        assert_eq!(tool_output(&request).as_deref(), Some("out"));
    }

    #[test]
    fn output_before_the_latest_user_message_does_not_count() {
        let request = json!({ "input": [
            { "type": "function_call_output", "call_id": "c", "output": "out" },
            { "type": "message", "role": "user", "content": [] },
        ]});
        assert!(!answers_tool(&request));
    }
}
