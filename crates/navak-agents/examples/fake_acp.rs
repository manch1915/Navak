//! A stand-in for an ACP agent, for the offline tests of `navak_agents::acp`.
//!
//! It speaks the part of ACP v1 the client uses, in the shapes recorded from
//! OpenCode 1.19.6 (`tests/fixtures/acp/`): `initialize`, `session/new`,
//! `session/load`, `session/resume`, `session/set_config_option`,
//! `session/prompt`, `session/cancel` and `session/request_permission`.
//! Words in a prompt change the turn:
//!
//! - `hello` — answer `hi` and end the turn;
//! - `stop:<reason>` — end the turn with that `stopReason`, known or not;
//! - `ask` (or `ask:<command>`) — start a shell call of `echo hi` (or of the
//!   command), ask permission and answer with the outcome
//!   (`outcome: <option id>` or `outcome: cancelled`);
//! - `hang` — answer nothing until `session/cancel`, then end `cancelled`;
//! - `spawn` — start a copy of itself that only sleeps (`fake_acp sleep`)
//!   and answer `child: <pid>`, to show what happens to the agent's own
//!   children.
//!
//! It always ends on its own: when stdin closes, on a line that is not JSON,
//! and after two minutes whatever happens. `fake_acp sleep` ends after one
//! minute.

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};

const LIFETIME: Duration = Duration::from_secs(120);
const SLEEP: Duration = Duration::from_secs(60);
const SESSION: &str = "ses_fake";

fn main() {
    if std::env::args().nth(1).as_deref() == Some("sleep") {
        std::thread::sleep(SLEEP);
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(LIFETIME);
        std::process::exit(3);
    });
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut agent = Agent {
        mode: "build".to_owned(),
        next_request: 0,
    };
    while let Some(Ok(line)) = lines.next() {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            std::process::exit(2);
        };
        if !agent.handle(&message, &mut lines) {
            return;
        }
    }
}

struct Agent {
    mode: String,
    next_request: i64,
}

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn update(update: Value) {
    send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": SESSION, "update": update },
    }));
}

fn reply(id: &Value, result: Value) {
    send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
}

impl Agent {
    fn config(&self) -> Value {
        json!([
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "fake/small",
              "options": [{ "value": "fake/small", "name": "Small" }, { "value": "fake/big", "name": "Big" }] },
            { "id": "mode", "name": "Session Mode", "category": "mode", "type": "select",
              "currentValue": self.mode,
              "options": [{ "value": "build", "name": "build" }, { "value": "plan", "name": "plan" }] }
        ])
    }

    /// Handles one message; `false` ends the process.
    fn handle(
        &mut self,
        message: &Value,
        lines: &mut impl Iterator<Item = std::io::Result<String>>,
    ) -> bool {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        match message["method"].as_str().unwrap_or("") {
            "initialize" => reply(
                &id,
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "mcpCapabilities": { "http": true, "sse": false },
                        "promptCapabilities": { "image": true, "embeddedContext": true },
                        "sessionCapabilities": { "resume": {}, "list": {} }
                    },
                    "authMethods": [],
                    "agentInfo": { "name": "fake", "version": "0.0.1" }
                }),
            ),
            "session/new" | "session/resume" => {
                reply(
                    &id,
                    json!({ "sessionId": SESSION, "configOptions": self.config() }),
                );
            }
            "session/load" => {
                update(
                    json!({ "sessionUpdate": "user_message_chunk", "messageId": "m1",
                               "content": { "type": "text", "text": "earlier question" } }),
                );
                update(
                    json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m2",
                               "content": { "type": "text", "text": "earlier answer" } }),
                );
                reply(&id, json!({ "configOptions": self.config() }));
            }
            "session/set_config_option" => {
                if message["params"]["configId"] == "mode" {
                    self.mode = message["params"]["value"]
                        .as_str()
                        .unwrap_or("build")
                        .to_owned();
                }
                reply(&id, json!({ "configOptions": self.config() }));
            }
            "session/prompt" => return self.prompt(&id, &message["params"], lines),
            "session/cancel" => {}
            _ if message.get("method").is_some() && !id.is_null() => send(&json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": "method not found" }
            })),
            // An answer or notification nobody waits for.
            _ => {}
        }
        true
    }

    fn prompt(
        &mut self,
        id: &Value,
        params: &Value,
        lines: &mut impl Iterator<Item = std::io::Result<String>>,
    ) -> bool {
        let text = params["prompt"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let end = |reason: &str| {
            update(
                json!({ "sessionUpdate": "usage_update", "used": 120, "size": 1000,
                           "cost": { "amount": 0.25, "currency": "USD" } }),
            );
            reply(
                id,
                json!({ "stopReason": reason,
                              "usage": { "inputTokens": 100, "outputTokens": 5, "thoughtTokens": 2,
                                         "cachedReadTokens": 20, "totalTokens": 127 } }),
            );
        };
        if let Some(reason) = text.strip_prefix("stop:") {
            end(reason);
        } else if text == "ask" || text.starts_with("ask:") {
            let command = text.strip_prefix("ask:").unwrap_or("echo hi").to_owned();
            update(
                json!({ "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "bash",
                           "kind": "execute", "status": "pending", "rawInput": {} }),
            );
            update(
                json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_1",
                           "status": "in_progress", "title": command,
                           "rawInput": { "command": command } }),
            );
            let request = self.next_request;
            self.next_request += 1;
            send(&json!({
                "jsonrpc": "2.0", "id": request, "method": "session/request_permission",
                "params": { "sessionId": SESSION,
                    "toolCall": { "toolCallId": "call_1", "title": command, "kind": "execute",
                                  "status": "pending", "rawInput": { "command": command } },
                    "options": [
                        { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                        { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                        { "optionId": "reject", "kind": "reject_once", "name": "Reject" }
                    ] }
            }));
            let mut outcome = None;
            let mut cancelled = false;
            while outcome.is_none() {
                let Some(Ok(line)) = lines.next() else {
                    return false;
                };
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    return false;
                };
                if message["method"] == "session/cancel" {
                    cancelled = true;
                } else if message["id"] == request && message.get("method").is_none() {
                    let answer = &message["result"]["outcome"];
                    outcome = Some(match answer["outcome"].as_str() {
                        Some("selected") => answer["optionId"].as_str().unwrap_or("").to_owned(),
                        _ => "cancelled".to_owned(),
                    });
                } else if !self.handle(&message, lines) {
                    return false;
                }
            }
            let outcome = outcome.unwrap_or_default();
            let failed = outcome == "reject" || outcome == "cancelled";
            update(
                json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_1",
                           "status": if failed { "failed" } else { "completed" },
                           "content": [{ "type": "content",
                                         "content": { "type": "text", "text": "hi\r\n" } }] }),
            );
            update(
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m3",
                           "content": { "type": "text", "text": format!("outcome: {outcome}") } }),
            );
            end(if cancelled { "cancelled" } else { "end_turn" });
        } else if text == "hang" {
            loop {
                let Some(Ok(line)) = lines.next() else {
                    return false;
                };
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    return false;
                };
                if message["method"] == "session/cancel" {
                    break;
                }
            }
            end("cancelled");
        } else if text == "spawn" {
            let child = std::env::current_exe()
                .ok()
                .and_then(|exe| navak_win::spawn::command(exe).arg("sleep").spawn().ok());
            let pid = child.as_ref().map_or(0, std::process::Child::id);
            update(
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m4",
                           "content": { "type": "text", "text": format!("child: {pid}") } }),
            );
            end("end_turn");
        } else {
            update(
                json!({ "sessionUpdate": "agent_thought_chunk", "messageId": "t1",
                           "content": { "type": "text", "text": "thinking" } }),
            );
            update(
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m5",
                           "content": { "type": "text", "text": "hi" } }),
            );
            end("end_turn");
        }
        true
    }
}
