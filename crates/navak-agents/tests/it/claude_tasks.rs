//! Task lists and next-prompt suggestions on real, sanitized CLI 2.1.302
//! recordings: `tasks_todo` (`TaskCreate`/`TaskUpdate`, haiku with
//! `CLAUDE_CODE_ENABLE_TODO_TOOLS=1`), `tasks_todowrite` (`TodoWrite`, the same
//! plus `CLAUDE_CODE_ENABLE_TASKS=0`) and `prompt_suggestion`. The transcripts
//! of the two task sessions sit in `transcript/` under the same names.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::path::PathBuf;

use navak_agents::claude::parse_line;
use navak_agents::claude::transcript;
use navak_core::event::{AgentEvent, TaskEntry, TaskOp, TaskReport, TaskStatus};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude")
}

fn live(name: &str) -> Vec<AgentEvent> {
    std::fs::read_to_string(root().join(format!("{name}.jsonl")))
        .unwrap()
        .lines()
        .flat_map(|line| parse_line(line).unwrap())
        .collect()
}

fn from_transcript(name: &str) -> Vec<AgentEvent> {
    let path = root().join("transcript").join(format!("{name}.jsonl"));
    transcript::read_page(&path, None, 1000)
        .unwrap()
        .items
        .into_iter()
        .map(|item| item.event)
        .collect()
}

/// `(tool_use_id, report)` of every tool result, in order.
fn reports(events: &[AgentEvent]) -> Vec<(String, Option<TaskReport>)> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolResult {
                tool_use_id, tasks, ..
            } => Some((tool_use_id.clone(), tasks.as_deref().cloned())),
            _ => None,
        })
        .collect()
}

fn task(id: &str, status: TaskStatus) -> TaskEntry {
    TaskEntry {
        id: Some(id.to_owned()),
        status: Some(status),
        ..TaskEntry::default()
    }
}

#[test]
fn task_create_results_should_bring_the_ids_and_updates_the_status_changes() {
    let found: Vec<TaskReport> = reports(&live("tasks_todo"))
        .into_iter()
        .filter_map(|(_, report)| report)
        .collect();

    let created: Vec<_> = found
        .iter()
        .filter(|r| r.op == TaskOp::Created)
        .map(|r| (r.tasks[0].id.clone(), r.tasks[0].subject.clone()))
        .collect();
    assert_eq!(
        created,
        [
            (Some("1".into()), Some("Сосчитать до трёх".into())),
            (Some("2".into()), Some("Write the word beta".into())),
            (Some("3".into()), Some("Проверить итог".into())),
        ]
    );
    let updates: Vec<TaskEntry> = found
        .iter()
        .filter(|r| r.op == TaskOp::Updated)
        .map(|r| r.tasks[0].clone())
        .collect();
    let mut expected = Vec::new();
    for id in ["1", "2", "3"] {
        expected.push(task(id, TaskStatus::InProgress));
        expected.push(task(id, TaskStatus::Completed));
    }
    assert_eq!(updates, expected);
}

#[test]
fn the_tool_search_result_before_the_task_tools_should_carry_no_report() {
    let all = reports(&live("tasks_todo"));

    // The CLI defers the task tools: the first call loads them.
    assert_eq!(all.len(), 10);
    assert_eq!(all[0].1, None);
}

#[test]
fn todo_write_results_should_bring_the_whole_new_list() {
    let lists: Vec<TaskReport> = reports(&live("tasks_todowrite"))
        .into_iter()
        .filter_map(|(_, report)| report)
        .collect();

    assert_eq!(lists.len(), 4);
    assert!(
        lists
            .iter()
            .all(|r| r.op == TaskOp::Replaced && r.omitted == 0)
    );
    let first = &lists[0].tasks;
    assert_eq!(first.len(), 3);
    assert_eq!(first[0].id, None);
    assert_eq!(first[0].subject.as_deref(), Some("Сосчитать до трёх"));
    assert_eq!(first[0].status, Some(TaskStatus::InProgress));
    assert_eq!(first[0].active_form.as_deref(), Some("Считаю до трёх"));
    let last = &lists[3].tasks;
    assert!(last.iter().all(|t| t.status == Some(TaskStatus::Completed)));
}

#[test]
fn the_transcript_should_give_the_same_reports_as_the_live_stream() {
    for name in ["tasks_todo", "tasks_todowrite"] {
        let streamed = reports(&live(name));
        let read = reports(&from_transcript(name));

        assert!(
            streamed.iter().any(|(_, report)| report.is_some()),
            "{name}"
        );
        assert_eq!(read, streamed, "{name}");
    }
}

#[test]
fn a_suggestion_should_arrive_after_the_second_turn_only() {
    let events = live("prompt_suggestion");
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted(_) => Some("turn"),
            AgentEvent::PromptSuggestion { .. } => Some("suggestion"),
            _ => None,
        })
        .collect();

    assert_eq!(kinds, ["turn", "turn", "suggestion"]);
    assert!(events.contains(&AgentEvent::PromptSuggestion {
        text: "Now name one tertiary colour.".to_owned(),
        turn_id: None,
    }));
}
