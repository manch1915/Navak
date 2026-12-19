//! The structured result of Claude Code's task-list tools, cut down to the
//! task fields a client shows.
//!
//! Claude Code puts a tool's structured result next to its text result:
//! `tool_use_result` on the stream-json line, `toolUseResult` in the
//! transcript record. The result does not name its tool, and the call it
//! answers may sit on another transcript page, so the tool is recognized by
//! the shape of the result alone (recorded on CLI 2.1.302, see
//! `docs/protocol-claude.md`):
//!
//! - `TaskCreate`: `{"task": {"id": "1", "subject": "…"}}`;
//! - `TaskUpdate`: `{"success": true, "taskId": "1", "updatedFields": […],
//!   "statusChange": {"from": "pending", "to": "in_progress"}}`;
//! - `TodoWrite`: `{"oldTodos": […], "newTodos": [{"content", "status", "activeForm"}]}`.
//!
//! Key names are read in every spelling the CLI is known to accept for the
//! arguments (`taskId`/`task_id`/`id`, `activeForm`/`active_form`), since the
//! CLI forgives near-miss keys in calls and might echo them.

use navak_core::event::{
    MAX_REPORTED_TASKS, MAX_TASK_ID_BYTES, MAX_TASK_TEXT_BYTES, TaskEntry, TaskOp, TaskReport,
    TaskStatus, clip,
};
use serde_json::{Map, Value};

/// The task report for a tool's structured result, or `None` when the
/// result is not one of a task-list tool.
pub fn task_report(result: &Value) -> Option<TaskReport> {
    let object = result.as_object()?;
    if let Some(todos) = object.get("newTodos").and_then(Value::as_array) {
        return Some(replaced(todos));
    }
    if let Some(task) = object.get("task").and_then(Value::as_object) {
        let entry = entry(task);
        // An object without an id is not a created task: nothing could
        // refer to it later.
        entry.id.as_ref()?;
        return Some(TaskReport {
            op: TaskOp::Created,
            tasks: vec![TaskEntry {
                status: entry.status.or(Some(TaskStatus::Pending)),
                ..entry
            }],
            omitted: 0,
        });
    }
    let id = id_of(object)?;
    // A bare `{"success": true, "id": …}` is too generic to be taken for a
    // task: an update names the task as such or says what it changed.
    let looks_like_update = ["taskId", "task_id", "updatedFields", "statusChange"]
        .iter()
        .any(|key| object.contains_key(*key));
    if !looks_like_update || object.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let status = object
        .get("statusChange")
        .and_then(|change| change.get("to"))
        .and_then(Value::as_str)
        .map(TaskStatus::from_wire);
    Some(TaskReport {
        op: TaskOp::Updated,
        tasks: vec![TaskEntry {
            id: Some(id),
            status,
            ..TaskEntry::default()
        }],
        omitted: 0,
    })
}

fn replaced(todos: &[Value]) -> TaskReport {
    let tasks: Vec<TaskEntry> = todos
        .iter()
        .filter_map(Value::as_object)
        .take(MAX_REPORTED_TASKS)
        .map(entry)
        .collect();
    let omitted = todos
        .iter()
        .filter(|todo| todo.is_object())
        .count()
        .saturating_sub(tasks.len());
    TaskReport {
        op: TaskOp::Replaced,
        tasks,
        omitted: u32::try_from(omitted).unwrap_or(u32::MAX),
    }
}

fn entry(task: &Map<String, Value>) -> TaskEntry {
    TaskEntry {
        id: id_of(task),
        subject: text(task, &["subject", "content"], MAX_TASK_TEXT_BYTES),
        status: text(task, &["status"], MAX_TASK_TEXT_BYTES)
            .map(|word| TaskStatus::from_wire(&word)),
        active_form: text(task, &["activeForm", "active_form"], MAX_TASK_TEXT_BYTES),
    }
}

fn id_of(object: &Map<String, Value>) -> Option<String> {
    ["taskId", "task_id", "id"]
        .iter()
        .find_map(|key| match object.get(*key)? {
            Value::String(id) if !id.is_empty() => Some(clip(id, MAX_TASK_ID_BYTES)),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        })
}

fn text(object: &Map<String, Value>, keys: &[&str], max: usize) -> Option<String> {
    keys.iter()
        .find_map(|key| object.get(*key)?.as_str())
        .map(|value| clip(value, max))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(report: Option<TaskReport>) -> (TaskOp, TaskEntry) {
        let mut report = report.unwrap();
        assert_eq!(report.tasks.len(), 1);
        (report.op, report.tasks.remove(0))
    }

    #[test]
    fn a_created_task_should_keep_its_id_and_cyrillic_subject_and_start_pending() {
        let (op, task) = one(task_report(
            &json!({"task": {"id": "1", "subject": "Сосчитать до трёх"}}),
        ));

        assert_eq!(op, TaskOp::Created);
        assert_eq!(task.id.as_deref(), Some("1"));
        assert_eq!(task.subject.as_deref(), Some("Сосчитать до трёх"));
        assert_eq!(task.status, Some(TaskStatus::Pending));
    }

    #[test]
    fn an_update_should_carry_the_id_and_the_new_status() {
        let (op, task) = one(task_report(&json!({
            "success": true, "taskId": "3", "updatedFields": ["status"],
            "statusChange": {"from": "pending", "to": "in_progress"}
        })));

        assert_eq!(op, TaskOp::Updated);
        assert_eq!(task.id.as_deref(), Some("3"));
        assert_eq!(task.status, Some(TaskStatus::InProgress));
        assert_eq!(task.subject, None);
    }

    #[test]
    fn every_spelling_of_the_id_and_active_form_should_be_read() {
        for key in ["taskId", "task_id", "id"] {
            let (_, task) = one(task_report(
                &json!({"success": true, key: 7, "updatedFields": ["status"]}),
            ));
            assert_eq!(task.id.as_deref(), Some("7"), "{key}");
        }
        let report = task_report(&json!({"newTodos": [
            {"content": "a", "status": "pending", "activeForm": "A-ing"},
            {"content": "b", "status": "pending", "active_form": "B-ing"}
        ]}))
        .unwrap();
        let forms: Vec<_> = report
            .tasks
            .iter()
            .map(|t| t.active_form.as_deref())
            .collect();
        assert_eq!(forms, [Some("A-ing"), Some("B-ing")]);
    }

    #[test]
    fn a_failed_update_or_an_unrelated_result_should_report_nothing() {
        assert_eq!(task_report(&json!({"success": false, "taskId": "1"})), None);
        assert_eq!(
            task_report(&json!({"matches": [], "query": "select:TodoWrite"})),
            None
        );
        assert_eq!(task_report(&json!({"success": true, "id": "1"})), None);
        assert_eq!(task_report(&json!({"task": {"subject": "no id"}})), None);
        assert_eq!(task_report(&json!("Error: no such task")), None);
    }

    #[test]
    fn an_unknown_status_should_be_kept_as_a_bounded_word() {
        let long = "x".repeat(500);
        let report = task_report(&json!({"newTodos": [
            {"content": "a", "status": "blocked"},
            {"content": "b", "status": long}
        ]}))
        .unwrap();

        assert_eq!(
            report.tasks[0].status,
            Some(TaskStatus::Other("blocked".to_owned()))
        );
        assert_eq!(
            report.tasks[1].status,
            Some(TaskStatus::Other("x".repeat(MAX_TASK_ID_BYTES)))
        );
    }

    #[test]
    fn a_long_list_and_long_texts_should_be_cut_to_their_bounds() {
        let subject = "ж".repeat(MAX_TASK_TEXT_BYTES); // two bytes per letter
        let todos: Vec<Value> = (0..MAX_REPORTED_TASKS + 5)
            .map(|_| json!({"content": subject, "status": "pending"}))
            .collect();

        let report = task_report(&json!({ "newTodos": todos })).unwrap();

        assert_eq!(report.op, TaskOp::Replaced);
        assert_eq!(report.tasks.len(), MAX_REPORTED_TASKS);
        assert_eq!(report.omitted, 5);
        let kept = report.tasks[0].subject.as_deref().unwrap();
        assert_eq!(kept.len(), MAX_TASK_TEXT_BYTES);
        assert!(kept.chars().all(|c| c == 'ж'));
    }

    #[test]
    fn a_huge_id_should_be_cut() {
        let (_, task) = one(task_report(
            &json!({"task": {"id": "9".repeat(10_000), "subject": "s"}}),
        ));

        assert_eq!(task.id.map(|id| id.len()), Some(MAX_TASK_ID_BYTES));
    }
}
