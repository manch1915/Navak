//! Task lists and next-step suggestions of the stand-in engine
//! (`--tasks N`, protocol 1.9 and 1.11).
//!
//! Every transcript ends with a turn whose `TodoWrite` lists `N` tasks:
//! three in four done, one running, the rest waiting, so the strip shows on
//! opening. Every message sent then gets a turn of its own: the agent
//! writes the whole list again with every task done, the turn ends under
//! the id `turn-<n>`, and a suggestion follows, except after the second
//! message. Before each suggestion comes a late one for the turn before,
//! which the window must not offer.

use navak_core::event::{
    AgentEvent, ContentBlock, TaskEntry, TaskOp, TaskReport, TaskStatus, TokenUsage, TurnOutcome,
    TurnSummary,
};
use serde_json::json;

/// The suggested next message: 27 characters.
pub(crate) const SUGGESTION: &str = "Запусти тесты и покажи итог";

/// The message the suggestion is withheld after.
const SILENT_TURN: i64 = 2;

fn todo_write(prefix: &str, tasks: usize, done: impl Fn(usize) -> TaskStatus) -> Vec<AgentEvent> {
    let tool = format!("{prefix}-todo");
    let subjects: Vec<(String, String)> = (0..tasks)
        .map(|n| {
            (
                format!("Задача {}: проверить ленту, шаг {}", n + 1, n + 1),
                format!("Проверяю шаг {}", n + 1),
            )
        })
        .collect();
    vec![
        AgentEvent::AssistantMessage {
            blocks: vec![ContentBlock::ToolUse {
                tool_kind: None,
                canonical: None,
                id: tool.clone(),
                name: "TodoWrite".to_owned(),
                input: json!({
                    "todos": subjects
                        .iter()
                        .enumerate()
                        .map(|(n, (content, form))| json!({
                            "content": content,
                            "activeForm": form,
                            "status": status_word(&done(n)),
                        }))
                        .collect::<Vec<_>>()
                }),
            }],
            parent_tool_use_id: None,
            id: Some(format!("{prefix}-call")),
            usage: None,
        },
        AgentEvent::ToolResult {
            tool_kind: None,
            tool_use_id: tool,
            content: "Todos have been modified successfully.".to_owned(),
            is_error: false,
            parent_tool_use_id: None,
            id: Some(format!("{prefix}-result")),
            truncated: None,
            images: Vec::new(),
            tasks: Some(Box::new(TaskReport {
                op: TaskOp::Replaced,
                tasks: subjects
                    .into_iter()
                    .enumerate()
                    .map(|(n, (subject, form))| TaskEntry {
                        id: None,
                        subject: Some(subject),
                        status: Some(done(n)),
                        active_form: Some(form),
                    })
                    .collect(),
                omitted: 0,
            })),
        },
    ]
}

fn status_word(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Completed => "completed",
        TaskStatus::InProgress => "in_progress",
        _ => "pending",
    }
}

fn turn_end(id: String) -> AgentEvent {
    AgentEvent::TurnCompleted(TurnSummary {
        outcome: TurnOutcome::Completed,
        result: None,
        terminal_reason: None,
        duration_ms: 12_400,
        total_cost_usd: None,
        session_id: Some("fake".to_owned()),
        turn_id: None,
        usage: Some(TokenUsage {
            input_tokens: 400,
            output_tokens: 2_000,
            cache_read_input_tokens: 16_000,
            cache_creation_input_tokens: 0,
        }),
        duration_api_ms: None,
        num_turns: Some(3),
        id: Some(id),
    })
}

/// The turn at the end of every transcript: `tasks` tasks, three in four
/// done, the next one running. It is still going: no end of turn.
pub(crate) fn transcript_turn(tasks: usize) -> Vec<AgentEvent> {
    let done = tasks * 3 / 7;
    let mut events = vec![AgentEvent::UserMessage {
        id: Some("tasks-user".to_owned()),
        text: "Пройди список задач по ленте.".to_owned(),
        truncated: None,
        images: Vec::new(),
    }];
    events.extend(todo_write("tasks-start", tasks, |n| {
        if n < done {
            TaskStatus::Completed
        } else if n == done {
            TaskStatus::InProgress
        } else {
            TaskStatus::Pending
        }
    }));
    events
}

/// The turn that answers message `n`: the list done, an edit, the end of
/// the turn `turn-<n>`.
pub(crate) fn reply_turn(n: i64, tasks: usize) -> Vec<AgentEvent> {
    let prefix = format!("reply-{n}");
    let mut events = todo_write(&prefix, tasks, |_| TaskStatus::Completed);
    events.push(AgentEvent::AssistantMessage {
        blocks: vec![ContentBlock::ToolUse {
            tool_kind: None,
            canonical: None,
            id: format!("{prefix}-edit"),
            name: "Edit".to_owned(),
            input: json!({ "file_path": "src/feed.rs", "old_string": "a", "new_string": "b" }),
        }],
        parent_tool_use_id: None,
        id: Some(format!("{prefix}-edit-call")),
        usage: None,
    });
    events.push(AgentEvent::ToolResult {
        tool_kind: None,
        tool_use_id: format!("{prefix}-edit"),
        content: "ok".to_owned(),
        is_error: false,
        parent_tool_use_id: None,
        id: Some(format!("{prefix}-edit-result")),
        truncated: None,
        images: Vec::new(),
        tasks: None,
    });
    events.push(AgentEvent::AssistantMessage {
        blocks: vec![ContentBlock::Text {
            text: "Все задачи закрыты.".to_owned(),
        }],
        parent_tool_use_id: None,
        id: Some(format!("{prefix}-answer")),
        usage: None,
    });
    events.push(turn_end(turn_id(n)));
    events
}

/// The id of the turn that answers message `n`.
pub(crate) fn turn_id(n: i64) -> String {
    format!("turn-{n}")
}

/// The suggestions that follow turn `n`, as `(text, turn id)`: a late one
/// for the turn before, then the real one, if any.
pub(crate) fn suggestions(n: i64) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if n > 1 {
        out.push(("Устаревшая подсказка", turn_id(n - 1)));
    }
    if n != SILENT_TURN {
        out.push((SUGGESTION, turn_id(n)));
    }
    out
}
