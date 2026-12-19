//! Turning lines of the agents' transcripts into search events.
//!
//! Only the text worth finding is taken: messages, tool calls (name and arguments) and
//! what tools returned. Pictures, reasoning, duplicated tool results (`toolUseResult`),
//! injected environment blocks and service lines are left out. A line that is not JSON
//! or not one of these is skipped, never an error: the files are written by other
//! programs and may be cut off or of a newer format.

use std::collections::HashMap;

use navak_core::model::AgentKind;
use navak_search::{Event, Role, TOOL_OUTPUT_CAP};
use serde_json::Value;

/// Tool output kept before masking: the cap plus what masking may need to see a secret
/// that starts before the cut whole. Masking and the final cut happen in
/// `navak_search::PreparedSession`.
const RAW_TOOL_OUTPUT: usize = TOOL_OUTPUT_CAP + navak_redact::MAX_HOLD;

/// What one transcript's lines yield, and what they tell about the session.
#[derive(Debug, Default)]
pub(crate) struct LineReader {
    /// The session's working folder, once a line names it.
    pub(crate) project: Option<String>,
    /// Tool names by call id, to name the outputs.
    tools: HashMap<String, String>,
    pub(super) extra_tool_lookahead: usize,
}

impl LineReader {
    /// A reader that already knows the session's working folder, if any.
    pub(crate) fn with_project(project: Option<String>) -> Self {
        Self {
            project,
            tools: HashMap::new(),
            extra_tool_lookahead: 0,
        }
    }

    /// Reads one line written at byte `position`; events go to `out`.
    pub(crate) fn read(
        &mut self,
        agent: AgentKind,
        position: u64,
        line: &[u8],
        out: &mut Vec<Event>,
    ) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        match agent {
            AgentKind::Claude => self.claude(position, &value, out),
            AgentKind::Codex => self.codex(position, &value, out),
            // No transcript of an ACP agent is indexed.
            AgentKind::Other(_) => {}
        }
    }

    fn claude(&mut self, position: u64, v: &Value, out: &mut Vec<Event>) {
        let kind = str_of(v, "type");
        if kind != "user" && kind != "assistant" {
            return;
        }
        if self.project.is_none()
            && let Some(cwd) = v
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
        {
            self.project = Some(cwd.to_owned());
        }
        let time = time_of(v);
        let role = if kind == "user" {
            Role::User
        } else {
            Role::Assistant
        };
        let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
            return;
        };
        let mut push = |role: Role, tool: Option<String>, text: String| {
            out.push(Event {
                position,
                time,
                role,
                tool,
                text,
            });
        };
        match content {
            Value::String(s) => push(role, None, s.clone()),
            Value::Array(blocks) => {
                for b in blocks {
                    match str_of(b, "type") {
                        "text" => push(role, None, str_of(b, "text").to_owned()),
                        "tool_use" => {
                            let name = str_of(b, "name").to_owned();
                            if let Some(id) = b.get("id").and_then(Value::as_str) {
                                self.tools.insert(id.to_owned(), name.clone());
                            }
                            let input = b.get("input").map(Value::to_string).unwrap_or_default();
                            push(Role::ToolCall, non_empty(name), input);
                        }
                        "tool_result" => {
                            let tool = b
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .and_then(|id| self.tools.get(id))
                                .cloned();
                            let text = match b.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Array(parts)) => parts
                                    .iter()
                                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                _ => String::new(),
                            };
                            push(
                                Role::ToolOutput,
                                tool,
                                cap_output(text, self.extra_tool_lookahead),
                            );
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn codex(&mut self, position: u64, v: &Value, out: &mut Vec<Event>) {
        let Some(payload) = v.get("payload") else {
            return;
        };
        match str_of(v, "type") {
            "session_meta" | "turn_context" => {
                if self.project.is_none()
                    && let Some(cwd) = payload
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|c| !c.is_empty())
                {
                    self.project = Some(cwd.to_owned());
                }
                return;
            }
            "response_item" => {}
            _ => return,
        }
        let time = time_of(v);
        let mut push = |role: Role, tool: Option<String>, text: String| {
            out.push(Event {
                position,
                time,
                role,
                tool,
                text,
            });
        };
        match str_of(payload, "type") {
            "message" => {
                let role = match str_of(payload, "role") {
                    "user" => Role::User,
                    "assistant" => Role::Assistant,
                    _ => return,
                };
                let Some(parts) = payload.get("content").and_then(Value::as_array) else {
                    return;
                };
                for part in parts {
                    let text = str_of(part, "text");
                    if role == Role::User && is_injected(text) {
                        continue;
                    }
                    push(role, None, text.to_owned());
                }
            }
            "function_call" | "custom_tool_call" => {
                let name = str_of(payload, "name").to_owned();
                if let Some(id) = payload.get("call_id").and_then(Value::as_str) {
                    self.tools.insert(id.to_owned(), name.clone());
                }
                let args = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .map(text_of)
                    .unwrap_or_default();
                push(Role::ToolCall, non_empty(name), args);
            }
            "local_shell_call" => {
                let command = payload
                    .get("action")
                    .and_then(|a| a.get("command"))
                    .map(text_of)
                    .unwrap_or_default();
                push(Role::ToolCall, Some("local_shell".to_owned()), command);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let tool = payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| self.tools.get(id))
                    .cloned();
                let text = payload.get("output").map(text_of).unwrap_or_default();
                push(
                    Role::ToolOutput,
                    tool,
                    cap_output(text, self.extra_tool_lookahead),
                );
            }
            _ => {}
        }
    }
}

/// Blocks Codex puts into the owner's turn itself: the environment and the project's
/// instructions. They repeat in every session and are not what the owner wrote.
fn is_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("# AGENTS.md instructions")
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A string value as it is, anything else as JSON text.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        Value::Object(o) => match o.get("content").or_else(|| o.get("output")) {
            Some(Value::String(s)) => s.clone(),
            _ => v.to_string(),
        },
        other => other.to_string(),
    }
}

fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

fn cap_output(mut text: String, extra: usize) -> String {
    let limit = RAW_TOOL_OUTPUT.saturating_add(extra);
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The line's `timestamp` in Unix seconds; 0 when it has none.
fn time_of(v: &Value) -> i64 {
    v.get("timestamp")
        .and_then(Value::as_str)
        .map_or(0, parse_rfc3339)
}

/// `2026-12-05T10:11:12.345Z` to Unix seconds; 0 when it does not parse. An offset
/// other than `Z` is applied.
pub(crate) fn parse_rfc3339(s: &str) -> i64 {
    let num = |a: usize, z: usize| s.get(a..z).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    ) else {
        return 0;
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return 0;
    }
    let mut secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se;
    // `+04:00` / `-05:30` after the seconds and any fraction.
    let tail = s.get(19..).unwrap_or("");
    let tail = tail.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = tail.chars().next().filter(|c| *c == '+' || *c == '-')
        && let (Some(oh), Some(om)) = (
            tail.get(1..3).and_then(|x| x.parse::<i64>().ok()),
            tail.get(4..6).and_then(|x| x.parse::<i64>().ok()),
        )
    {
        let offset = oh * 3600 + om * 60;
        secs += if sign == '+' { -offset } else { offset };
    }
    secs
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(agent: AgentKind, lines: &[&str]) -> (LineReader, Vec<Event>) {
        let mut r = LineReader::default();
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            r.read(agent, i as u64, l.as_bytes(), &mut out);
        }
        (r, out)
    }

    #[test]
    fn claude_lines_give_messages_calls_and_named_outputs() {
        let (r, out) = read(
            AgentKind::Claude,
            &[
                r#"{"type":"user","cwd":"C:/p","timestamp":"2026-12-05T10:00:00Z","message":{"content":"привет"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"passed"}]}]},"toolUseResult":{"stdout":"passed"}}"#,
                r#"{"type":"summary","summary":"x"}"#,
                "not json",
            ],
        );
        assert_eq!(r.project.as_deref(), Some("C:/p"));
        let got: Vec<_> = out
            .iter()
            .map(|e| (e.position, e.role, e.tool.as_deref(), e.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (0, Role::User, None, "привет"),
                (1, Role::Assistant, None, "ok"),
                (
                    1,
                    Role::ToolCall,
                    Some("Bash"),
                    r#"{"command":"cargo test"}"#
                ),
                (2, Role::ToolOutput, Some("Bash"), "passed"),
            ]
        );
        assert_eq!(out[0].time, parse_rfc3339("2026-12-05T10:00:00Z"));
    }

    #[test]
    fn codex_lines_skip_injected_blocks_and_reasoning() {
        let (r, out) = read(
            AgentKind::Codex,
            &[
                r#"{"type":"session_meta","payload":{"id":"u","cwd":"D:/w"}}"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix the build"}]}}"#,
                r#"{"type":"response_item","payload":{"type":"reasoning","summary":[]}}"#,
                r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"ls\"]}","call_id":"c1"}}"#,
                r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"main.rs"}}"#,
                r#"{"type":"event_msg","payload":{"type":"agent_message","message":"dup"}}"#,
            ],
        );
        assert_eq!(r.project.as_deref(), Some("D:/w"));
        let got: Vec<_> = out
            .iter()
            .map(|e| (e.role, e.tool.as_deref(), e.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Role::User, None, "fix the build"),
                (Role::ToolCall, Some("shell"), r#"{"command":["ls"]}"#),
                (Role::ToolOutput, Some("shell"), "main.rs"),
            ]
        );
    }

    #[test]
    fn times_with_offsets_and_fractions_parse_to_utc() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:10.5Z"), 10);
        assert_eq!(parse_rfc3339("1970-01-01T04:00:00+04:00"), 0);
        assert_eq!(parse_rfc3339("garbage"), 0);
    }

    #[test]
    fn long_tool_output_is_cut_on_a_char_boundary() {
        let text = "ж".repeat(RAW_TOOL_OUTPUT);
        let cut = cap_output(text, 0);
        assert!(cut.len() <= RAW_TOOL_OUTPUT && cut.len() > RAW_TOOL_OUTPUT - 2);
    }
}
