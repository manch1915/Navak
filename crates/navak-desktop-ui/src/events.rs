//! Decode the public JSONL response emitted by Codex CLI.
use serde_json::Value;
use std::io::{BufRead, Read as _};

const MAX_EVENT: u64 = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Reply {
    pub(super) session: Option<String>,
    pub(super) text: String,
    pub(super) completed: bool,
}

pub(super) fn read_reply(mut stream: impl BufRead) -> Result<Reply, String> {
    let mut result = Reply::default();
    loop {
        let mut row = Vec::new();
        let n = stream
            .by_ref()
            .take(MAX_EVENT + 1)
            .read_until(b'\n', &mut row)
            .map_err(|_| "Cannot read the Codex reply.")?;
        if n == 0 {
            break;
        }
        if n as u64 > MAX_EVENT {
            return Err("The Codex response exceeded the supported event size.".into());
        }
        if row.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let value: Value =
            serde_json::from_slice(&row).map_err(|_| "Codex returned an unreadable event.")?;
        match value["type"].as_str() {
            Some("thread.started") => {
                if let Some(id) = value["thread_id"].as_str().filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                        && !id.starts_with('-')
                }) {
                    result.session = Some(id.to_owned());
                }
            }
            Some("item.completed") if value["item"]["type"] == "agent_message" => {
                if let Some(s) = value["item"]["text"].as_str() {
                    if result.text.len() + s.len() + 2 > MAX_EVENT as usize {
                        return Err("The reply is too large to display.".into());
                    }
                    if !result.text.is_empty() {
                        result.text.push_str("\n\n");
                    }
                    result.text.push_str(s);
                }
            }
            Some("turn.completed") => result.completed = true,
            Some("turn.failed") => {
                return Err("Codex reported an error. Check your sign-in and connection.".into());
            }
            _ => {}
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::read_reply;
    use std::io::Cursor;

    #[test]
    fn displays_only_completed_assistant_messages() -> Result<(), String> {
        let data = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"test-1\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"text\":\"tool output\"}}\n",
            "{\"type\":\"error\",\"message\":\"retrying\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Hello\"}}\n",
            "{\"type\":\"turn.completed\"}\n"
        );
        let reply = read_reply(Cursor::new(data))?;
        assert_eq!(reply.session.as_deref(), Some("test-1"));
        assert_eq!(reply.text, "Hello");
        assert!(reply.completed);
        Ok(())
    }

    #[test]
    fn rejects_a_failed_turn_and_malformed_data() {
        assert!(read_reply(Cursor::new("{\"type\":\"turn.failed\"}\n")).is_err());
        assert!(read_reply(Cursor::new("invalid json")).is_err());
    }
}
