//! Plain-text rendering of agent events for the console.
//!
//! Pure functions so the format is unit-tested; the chat loop only prints.

use std::io::Write as _;

use navak_core::event::{
    AgentEvent, ContentBlock, SessionInfo, TaskOp, TaskReport, TaskStatus, TurnOutcome, TurnSummary,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;

/// Longest tool argument summary shown on a tool line.
const TOOL_INPUT_CHARS: usize = 80;
/// Longest tool output shown on a result line.
const TOOL_RESULT_CHARS: usize = 100;

pub(crate) use crate::session_list::one_line;

/// The most telling argument of a tool call: a shell command, a path or a
/// pattern when present, the compact JSON otherwise.
fn tool_input_summary(input: &Value) -> String {
    const KEYS: [&str; 5] = ["command", "file_path", "path", "pattern", "url"];
    let text = KEYS
        .iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .map_or_else(|| input.to_string(), str::to_owned);
    one_line(&text, TOOL_INPUT_CHARS)
}

/// `  > Bash: echo hi`
pub(crate) fn tool_line(name: &str, input: &Value) -> String {
    match input {
        Value::Object(map) if map.is_empty() => format!("  > {name}"),
        Value::Null => format!("  > {name}"),
        _ => format!("  > {name}: {}", tool_input_summary(input)),
    }
}

/// `  < hi` or `  < error: not found`
pub(crate) fn result_line(content: &str, is_error: bool) -> String {
    let text = one_line(content, TOOL_RESULT_CHARS);
    match (is_error, text.is_empty()) {
        (true, _) => format!("  < error: {text}"),
        (false, true) => "  < (no output)".to_owned(),
        (false, false) => format!("  < {text}"),
    }
}

/// Longest task text shown on a task line.
const TASK_CHARS: usize = 80;

/// `  [tasks created] #1 pending: Run the tests`, one line per reported task.
pub(crate) fn task_lines(report: &TaskReport) -> Vec<String> {
    let op = match &report.op {
        TaskOp::Created => "created",
        TaskOp::Updated => "updated",
        TaskOp::Replaced => "list",
        TaskOp::Other(word) => word.as_str(),
    };
    let mut lines: Vec<String> = report
        .tasks
        .iter()
        .map(|task| {
            let id = task
                .id
                .as_deref()
                .map_or_else(String::new, |id| format!(" #{id}"));
            let status = match &task.status {
                Some(TaskStatus::Pending) => " pending".to_owned(),
                Some(TaskStatus::InProgress) => " in progress".to_owned(),
                Some(TaskStatus::Completed) => " done".to_owned(),
                Some(TaskStatus::Deleted) => " deleted".to_owned(),
                Some(TaskStatus::Other(word)) => format!(" {word}"),
                None => String::new(),
            };
            let text = task
                .subject
                .as_deref()
                .map_or_else(String::new, |s| format!(": {}", one_line(s, TASK_CHARS)));
            format!("  [tasks {op}]{id}{status}{text}")
        })
        .collect();
    if report.omitted > 0 {
        lines.push(format!("  [tasks {op}] ...and {} more", report.omitted));
    }
    lines
}

/// `-- next? Run the tests`: the agent's guess at the next message.
pub(crate) fn suggestion_line(text: &str) -> String {
    format!("-- next? {}", one_line(text, USER_MESSAGE_CHARS))
}

/// `-- completed in 2.3 s, session 1234abcd-...`
pub(crate) fn turn_line(summary: &TurnSummary) -> String {
    let outcome = match summary.outcome {
        TurnOutcome::Completed => "completed",
        TurnOutcome::Interrupted => "interrupted",
        TurnOutcome::Failed => "failed",
    };
    let seconds = summary.duration_ms as f64 / 1000.0;
    let tokens = summary.usage.map_or_else(String::new, |usage| {
        format!(
            ", tokens: {} in ({} from cache), {} out",
            usage.context_tokens(),
            usage.cache_read_input_tokens,
            usage.output_tokens
        )
    });
    format!(
        "-- {outcome} in {seconds:.1} s, session {}{tokens}",
        summary.session_id.as_deref().unwrap_or("-")
    )
}

/// Longest user message shown on one line of a transcript.
const USER_MESSAGE_CHARS: usize = 160;

/// How a finished feed item reads in `navak transcript`: what the user
/// sent, the answer text, tool calls and results, turn ends.
pub(crate) fn feed_item_lines(event: &AgentEvent) -> Vec<String> {
    match event {
        AgentEvent::UserMessage { text, images, .. } => {
            let pictures = match images.len() {
                0 => String::new(),
                n => format!(" [{n} picture(s)]"),
            };
            vec![format!(
                "you> {}{pictures}",
                one_line(text, USER_MESSAGE_CHARS)
            )]
        }
        AgentEvent::AssistantMessage {
            blocks,
            parent_tool_use_id: None,
            ..
        } => blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.trim_end().to_owned()),
                ContentBlock::ToolUse { name, input, .. } => Some(tool_line(name, input)),
                _ => None,
            })
            .collect(),
        AgentEvent::ToolResult {
            content,
            is_error,
            truncated,
            images,
            tasks,
            parent_tool_use_id: None,
            ..
        } => {
            let mut line = result_line(content, *is_error);
            if let Some(cut) = truncated {
                line.push_str(&format!(" [{} bytes in all]", cut.total_bytes));
            }
            if !images.is_empty() {
                line.push_str(&format!(" [{} picture(s)]", images.len()));
            }
            let mut lines = vec![line];
            if let Some(report) = tasks {
                lines.extend(task_lines(report));
            }
            lines
        }
        AgentEvent::TurnCompleted(summary) => vec![turn_line(summary)],
        AgentEvent::ContextCompacted => vec!["-- context compacted".to_owned()],
        _ => Vec::new(),
    }
}

/// `== session 1234..., model claude-haiku, mode plan`
pub(crate) fn session_line(info: &SessionInfo) -> String {
    format!(
        "== session {}, model {}, mode {}",
        info.session_id, info.model, info.permission_mode
    )
}

/// What the chat loop should do with one event.
#[derive(Debug, PartialEq)]
pub(crate) enum Output {
    /// Append to the current line of answer text.
    Text(String),
    /// Print on a line of its own.
    Line(String),
    /// Print on a line of its own; the turn is over.
    TurnEnd(String),
    /// Nothing to show.
    Nothing,
}

/// Remembers what was already shown so repeated per-turn announcements print once.
#[derive(Debug, Default)]
pub(crate) struct Renderer {
    last_session: Option<String>,
}

impl Renderer {
    /// How to show `event`. Sub-agent text and tool traffic are hidden; only
    /// the main conversation is rendered.
    pub(crate) fn render(&mut self, event: &AgentEvent) -> Vec<Output> {
        match event {
            AgentEvent::SessionStarted(info) => {
                if self.last_session.as_deref() == Some(info.session_id.as_str()) {
                    vec![Output::Nothing]
                } else {
                    self.last_session = Some(info.session_id.clone());
                    vec![Output::Line(session_line(info))]
                }
            }
            AgentEvent::TextDelta {
                text,
                parent_tool_use_id: None,
            } => vec![Output::Text(text.clone())],
            // The finalized assistant message carries complete tool arguments,
            // which the streamed start does not, so tool lines come from here.
            AgentEvent::AssistantMessage {
                blocks,
                parent_tool_use_id: None,
                ..
            } => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { name, input, .. } => {
                        Some(Output::Line(tool_line(name, input)))
                    }
                    _ => None,
                })
                .collect(),
            AgentEvent::ToolResult {
                content,
                is_error,
                tasks,
                parent_tool_use_id: None,
                ..
            } => {
                let mut lines = vec![Output::Line(result_line(content, *is_error))];
                if let Some(report) = tasks {
                    lines.extend(task_lines(report).into_iter().map(Output::Line));
                }
                lines
            }
            AgentEvent::TurnCompleted(summary) => vec![Output::TurnEnd(turn_line(summary))],
            _ => vec![Output::Nothing],
        }
    }
}

/// Reads stdin lines on a background task; the channel closes at end of input.
pub(crate) fn stdin_lines() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).await.is_err() {
                break;
            }
        }
    });
    rx
}

/// Prints renderer output, keeping streamed text and whole lines apart.
#[derive(Debug, Default)]
pub(crate) struct Screen {
    mid_line: bool,
}

impl Screen {
    pub(crate) fn show(&mut self, output: Output) {
        let mut out = std::io::stdout().lock();
        let line = match output {
            Output::Nothing => return,
            Output::Text(text) => {
                let _ = write!(out, "{text}");
                let _ = out.flush();
                self.mid_line = !text.ends_with('\n');
                return;
            }
            Output::Line(line) | Output::TurnEnd(line) => line,
        };
        if self.mid_line {
            let _ = writeln!(out);
        }
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
        self.mid_line = false;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn summary(outcome: TurnOutcome) -> TurnSummary {
        TurnSummary {
            outcome,
            result: None,
            terminal_reason: None,
            duration_ms: 2345,
            total_cost_usd: None,
            session_id: Some("s1".into()),
            turn_id: None,
            usage: None,
            duration_api_ms: None,
            num_turns: None,
            id: None,
        }
    }

    #[test]
    fn turn_line_should_show_tokens_when_reported() {
        let mut turn = summary(TurnOutcome::Completed);
        turn.usage = Some(navak_core::event::TokenUsage {
            input_tokens: 2,
            output_tokens: 5,
            cache_read_input_tokens: 10,
            cache_creation_input_tokens: 3,
        });
        assert_eq!(
            turn_line(&turn),
            "-- completed in 2.3 s, session s1, tokens: 15 in (10 from cache), 5 out"
        );
    }

    #[test]
    fn feed_items_should_read_as_a_conversation() {
        let user = AgentEvent::UserMessage {
            id: None,
            text: "fix\nthe build".into(),
            truncated: None,
            images: Vec::new(),
        };
        let answer = AgentEvent::AssistantMessage {
            blocks: vec![ContentBlock::Text {
                text: "Done.\n".into(),
            }],
            parent_tool_use_id: None,
            id: None,
            usage: None,
        };
        assert_eq!(
            [feed_item_lines(&user), feed_item_lines(&answer)].concat(),
            ["you> fix the build", "Done."]
        );
    }

    #[test]
    fn one_line_flattens_whitespace() {
        assert_eq!(one_line("a\n  b\tc", 10), "a b c");
    }

    #[test]
    fn one_line_cuts_long_text_with_ellipsis() {
        assert_eq!(one_line("abcdefghij", 6), "abc...");
    }

    #[test]
    fn one_line_counts_characters_not_bytes() {
        assert_eq!(one_line("ёжик", 4), "ёжик");
    }

    #[test]
    fn tool_line_prefers_the_command() {
        assert_eq!(
            tool_line(
                "Bash",
                &json!({"command": "echo hi", "description": "say hi"})
            ),
            "  > Bash: echo hi"
        );
    }

    #[test]
    fn tool_line_falls_back_to_compact_json() {
        assert_eq!(tool_line("Todo", &json!({"n": 1})), r#"  > Todo: {"n":1}"#);
    }

    #[test]
    fn tool_line_without_arguments_is_just_the_name() {
        assert_eq!(tool_line("ListAgents", &json!({})), "  > ListAgents");
    }

    #[test]
    fn result_line_is_truncated() {
        let line = result_line(&"x".repeat(500), false);
        assert_eq!(line.chars().count(), "  < ".len() + TOOL_RESULT_CHARS);
    }

    #[test]
    fn error_result_is_marked() {
        assert_eq!(result_line("boom", true), "  < error: boom");
    }

    #[test]
    fn empty_result_says_so() {
        assert_eq!(result_line("  \n", false), "  < (no output)");
    }

    #[test]
    fn turn_line_shows_outcome_duration_and_session() {
        assert_eq!(
            turn_line(&summary(TurnOutcome::Interrupted)),
            "-- interrupted in 2.3 s, session s1"
        );
    }

    #[test]
    fn session_is_announced_once_per_id() {
        let mut renderer = Renderer::default();
        let event = AgentEvent::SessionStarted(Box::new(SessionInfo {
            session_id: "s1".into(),
            ..SessionInfo::default()
        }));
        renderer.render(&event);
        assert_eq!(renderer.render(&event), vec![Output::Nothing]);
    }

    #[test]
    fn sub_agent_text_is_hidden() {
        let event = AgentEvent::TextDelta {
            text: "x".into(),
            parent_tool_use_id: Some("t".into()),
        };
        assert_eq!(Renderer::default().render(&event), vec![Output::Nothing]);
    }

    #[test]
    fn main_text_is_streamed() {
        let event = AgentEvent::TextDelta {
            text: "hi".into(),
            parent_tool_use_id: None,
        };
        assert_eq!(
            Renderer::default().render(&event),
            vec![Output::Text("hi".into())]
        );
    }

    #[test]
    fn task_reports_should_show_ids_statuses_and_subjects() {
        use navak_core::event::TaskEntry;
        let report = TaskReport {
            op: TaskOp::Created,
            tasks: vec![TaskEntry {
                id: Some("1".into()),
                subject: Some("Сосчитать до трёх".into()),
                status: Some(TaskStatus::Pending),
                active_form: None,
            }],
            omitted: 2,
        };
        let update = TaskReport {
            op: TaskOp::Updated,
            tasks: vec![TaskEntry {
                id: Some("1".into()),
                status: Some(TaskStatus::Other("blocked".into())),
                ..TaskEntry::default()
            }],
            omitted: 0,
        };

        assert_eq!(
            task_lines(&report),
            [
                "  [tasks created] #1 pending: Сосчитать до трёх",
                "  [tasks created] ...and 2 more"
            ]
        );
        assert_eq!(task_lines(&update), ["  [tasks updated] #1 blocked"]);
        assert_eq!(
            suggestion_line(
                "run
 the tests"
            ),
            "-- next? run the tests"
        );
    }
}
