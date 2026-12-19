//! The agent's task list of a session, from the feed's items alone.
//!
//! Claude Code keeps a list of tasks in two ways: `TodoWrite` writes the
//! whole list on every call, and `TaskCreate`/`TaskUpdate` change it one task
//! at a time. The engine passes what each call did as a bounded
//! [`TaskReport`] on its `tool_result` (`docs/ipc.md`, «Список задач»); the
//! words the report leaves out (the running wording of a new task, the
//! new subject of an updated one) come from the call's arguments.
//!
//! [`TaskList::build`] replays the loaded items: the last `replaced` report
//! sets the list, `created` and `updated` after it change it in order. When
//! the start of the list may lie in history that is not loaded, or the
//! engine left tasks out, the list says it is incomplete rather than show
//! something untrue as whole.
//!
//! Only the main conversation counts: a sub-agent's own list is not the
//! session's.

use std::collections::HashMap;
use std::sync::Arc;

use navak_core::event::{
    AgentEvent, ContentBlock, FeedItem, MAX_TASK_TEXT_BYTES, TaskOp, TaskReport, TaskStatus,
};
use serde_json::Value;

use crate::requests::display::label;

/// Tool names whose calls change the task list.
const TASK_TOOLS: [&str; 3] = ["TodoWrite", "TaskCreate", "TaskUpdate"];

/// Where a task stands, as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskState {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
    /// A status this build does not know, shown as pending.
    Other(String),
}

impl TaskState {
    fn from_status(status: &TaskStatus) -> Option<Self> {
        Some(match status {
            TaskStatus::Pending => Self::Pending,
            TaskStatus::InProgress => Self::InProgress,
            TaskStatus::Completed => Self::Completed,
            TaskStatus::Deleted => return None,
            TaskStatus::Other(word) => Self::Other(word.clone()),
        })
    }
}

/// One task of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The agent's id of the task; `None` for a `TodoWrite` list.
    pub id: Option<Arc<str>>,
    /// What the task is.
    pub subject: String,
    /// The wording shown while it runs, when the agent gave one.
    pub active_form: Option<String>,
    /// Where it stands.
    pub state: TaskState,
    /// The call that last changed it: its card in the feed.
    pub tool_use_id: Arc<str>,
}

impl Task {
    /// What the list says the agent is doing now: the running wording, or
    /// the subject when there is none.
    pub fn doing(&self) -> &str {
        self.active_form
            .as_deref()
            .filter(|form| !form.trim().is_empty())
            .unwrap_or(&self.subject)
    }
}

/// The task list of a session. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskList {
    tasks: Vec<Task>,
    incomplete: bool,
}

impl TaskList {
    /// The list as the loaded `items` leave it. `has_older` says whether
    /// older history exists that is not loaded.
    pub fn build(items: &[FeedItem], has_older: bool) -> Self {
        // Only the last `replaced` and what follows it matter; the calls
        // before it are still read for their arguments.
        let start = items
            .iter()
            .rposition(|item| matches!(report(item), Some((_, r)) if r.op == TaskOp::Replaced))
            .unwrap_or(0);
        let mut calls: HashMap<&str, &Value> = HashMap::new();
        let mut list = Builder::default();
        for (index, item) in items.iter().enumerate() {
            match &item.event {
                AgentEvent::AssistantMessage {
                    blocks,
                    parent_tool_use_id: None,
                    ..
                } => {
                    for block in blocks {
                        if let ContentBlock::ToolUse {
                            id, name, input, ..
                        } = block
                            && TASK_TOOLS.contains(&name.as_str())
                        {
                            calls.insert(id.as_str(), input);
                        }
                    }
                }
                _ if index < start => {}
                _ => {
                    if let Some((tool_use_id, report)) = report(item) {
                        let input = calls.get(tool_use_id).copied();
                        list.apply(tool_use_id, report, input);
                    }
                }
            }
        }
        let incomplete = list.unknown_update
            || list.omitted
            || (has_older && !list.replaced && list.tasks.iter().any(Option::is_some));
        // The words come from the agent, and from the call's arguments
        // without the engine's bound: shown as inert, bounded labels.
        let shown = |text: &str| label(text, MAX_TASK_TEXT_BYTES);
        let tasks = list
            .tasks
            .into_iter()
            .flatten()
            .map(|mut task| {
                task.subject = shown(&task.subject);
                task.active_form = task.active_form.as_deref().map(shown);
                task
            })
            .collect();
        Self { tasks, incomplete }
    }

    /// The tasks in the agent's order.
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// Whether there are no tasks.
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Number of tasks.
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Number of finished tasks.
    pub fn done(&self) -> usize {
        self.tasks
            .iter()
            .filter(|task| task.state == TaskState::Completed)
            .count()
    }

    /// Whether every task is finished.
    pub fn all_done(&self) -> bool {
        self.done() == self.tasks.len()
    }

    /// The task being worked on: the first one in progress.
    pub fn current(&self) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|task| task.state == TaskState::InProgress)
    }

    /// Whether part of the list may be missing: its start is in history
    /// not loaded, a change named a task the list does not have, or the
    /// engine left tasks out of a long list.
    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }
}

/// The task report of a main-conversation result, with its call's id.
fn report(item: &FeedItem) -> Option<(&str, &TaskReport)> {
    match &item.event {
        AgentEvent::ToolResult {
            tool_use_id,
            parent_tool_use_id: None,
            tasks: Some(report),
            ..
        } => Some((tool_use_id.as_str(), report)),
        _ => None,
    }
}

#[derive(Default)]
struct Builder {
    /// Removed tasks leave a hole, so the positions in `by_id` hold.
    tasks: Vec<Option<Task>>,
    by_id: HashMap<Arc<str>, usize>,
    replaced: bool,
    unknown_update: bool,
    omitted: bool,
}

impl Builder {
    fn apply(&mut self, tool_use_id: &str, report: &TaskReport, input: Option<&Value>) {
        let call: Arc<str> = Arc::from(tool_use_id);
        match &report.op {
            TaskOp::Replaced => {
                let todos = input
                    .and_then(|input| input.get("todos"))
                    .and_then(Value::as_array);
                let tasks: Vec<Task> = report
                    .tasks
                    .iter()
                    .enumerate()
                    .filter_map(|(n, entry)| {
                        let argument = todos.and_then(|todos| todos.get(n));
                        let state = entry
                            .status
                            .as_ref()
                            .map_or(Some(TaskState::Pending), TaskState::from_status)?;
                        Some(Task {
                            id: entry.id.as_deref().map(Arc::from),
                            subject: entry
                                .subject
                                .clone()
                                .or_else(|| text_of(argument, &["content", "subject"]))
                                .unwrap_or_default(),
                            active_form: entry
                                .active_form
                                .clone()
                                .or_else(|| text_of(argument, &["activeForm", "active_form"])),
                            state,
                            tool_use_id: call.clone(),
                        })
                    })
                    .collect();
                self.by_id = tasks
                    .iter()
                    .enumerate()
                    .filter_map(|(n, task)| Some((task.id.clone()?, n)))
                    .collect();
                self.tasks = tasks.into_iter().map(Some).collect();
                self.replaced = true;
                self.unknown_update = false;
                self.omitted = report.omitted > 0;
            }
            TaskOp::Created => {
                for entry in &report.tasks {
                    let state = entry
                        .status
                        .as_ref()
                        .map_or(Some(TaskState::Pending), TaskState::from_status);
                    let id: Option<Arc<str>> = entry.id.as_deref().map(Arc::from);
                    if let Some(id) = &id
                        && let Some(old) = self.by_id.remove(id)
                    {
                        self.tasks[old] = None;
                    }
                    let Some(state) = state else { continue };
                    if let Some(id) = &id {
                        self.by_id.insert(id.clone(), self.tasks.len());
                    }
                    self.tasks.push(Some(Task {
                        id,
                        subject: entry
                            .subject
                            .clone()
                            .or_else(|| text_of(input, &["subject", "content"]))
                            .unwrap_or_default(),
                        active_form: entry
                            .active_form
                            .clone()
                            .or_else(|| text_of(input, &["activeForm", "active_form"])),
                        state,
                        tool_use_id: call.clone(),
                    }));
                }
                self.omitted |= report.omitted > 0;
            }
            TaskOp::Updated => {
                for entry in &report.tasks {
                    let Some(position) = entry
                        .id
                        .as_deref()
                        .and_then(|id| self.by_id.get(id).copied())
                    else {
                        self.unknown_update = true;
                        continue;
                    };
                    let Some(task) = self.tasks.get_mut(position).and_then(Option::as_mut) else {
                        continue;
                    };
                    let status = entry.status.clone().or_else(|| {
                        text_of(input, &["status"]).map(|word| TaskStatus::from_wire(&word))
                    });
                    if let Some(status) = &status {
                        match TaskState::from_status(status) {
                            Some(state) => task.state = state,
                            None => {
                                if let Some(id) = &task.id {
                                    self.by_id.remove(id);
                                }
                                self.tasks[position] = None;
                                continue;
                            }
                        }
                    }
                    if let Some(subject) = entry
                        .subject
                        .clone()
                        .or_else(|| text_of(input, &["subject"]))
                    {
                        task.subject = subject;
                    }
                    if let Some(form) = entry
                        .active_form
                        .clone()
                        .or_else(|| text_of(input, &["activeForm", "active_form"]))
                    {
                        task.active_form = Some(form);
                    }
                    task.tool_use_id = call.clone();
                }
            }
            TaskOp::Other(_) => {}
        }
    }
}

/// The first of `keys` that `value` has as a non-empty string.
fn text_of(value: Option<&Value>, keys: &[&str]) -> Option<String> {
    let value = value?;
    keys.iter()
        .filter_map(|key| value.get(key).and_then(Value::as_str))
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use navak_core::event::{TaskEntry, TaskReport};
    use serde_json::json;

    use super::*;
    use crate::feed::tests::{answer, call, items, result, user};

    fn tasks_result(tool: &str, op: TaskOp, tasks: Vec<TaskEntry>, omitted: u32) -> AgentEvent {
        match result(tool, "ok", false) {
            AgentEvent::ToolResult {
                tool_use_id,
                content,
                is_error,
                parent_tool_use_id,
                id,
                truncated,
                images,
                ..
            } => AgentEvent::ToolResult {
                tool_kind: None,
                tool_use_id,
                content,
                is_error,
                parent_tool_use_id,
                id,
                truncated,
                images,
                tasks: Some(Box::new(TaskReport { op, tasks, omitted })),
            },
            other => other,
        }
    }

    fn entry(id: Option<&str>, subject: Option<&str>, status: Option<TaskStatus>) -> TaskEntry {
        TaskEntry {
            id: id.map(str::to_owned),
            subject: subject.map(str::to_owned),
            status,
            active_form: None,
        }
    }

    fn create(n: usize, subject: &str, form: &str) -> Vec<AgentEvent> {
        let tool = format!("create-{n}");
        vec![
            call(
                &format!("c{n}"),
                &tool,
                "TaskCreate",
                json!({ "subject": subject, "description": "", "activeForm": form }),
            ),
            tasks_result(
                &tool,
                TaskOp::Created,
                vec![entry(
                    Some(&n.to_string()),
                    Some(subject),
                    Some(TaskStatus::Pending),
                )],
                0,
            ),
        ]
    }

    fn update(n: usize, task: &str, status: TaskStatus, input: Value) -> Vec<AgentEvent> {
        let tool = format!("update-{n}");
        vec![
            call(&format!("u{n}"), &tool, "TaskUpdate", input),
            tasks_result(
                &tool,
                TaskOp::Updated,
                vec![entry(Some(task), None, Some(status))],
                0,
            ),
        ]
    }

    fn todo_write(n: usize, todos: &[(&str, &str, TaskStatus)]) -> Vec<AgentEvent> {
        let tool = format!("todo-{n}");
        let input = json!({
            "todos": todos
                .iter()
                .map(|(content, form, _)| json!({ "content": content, "activeForm": form }))
                .collect::<Vec<_>>()
        });
        vec![
            call(&format!("w{n}"), &tool, "TodoWrite", input),
            tasks_result(
                &tool,
                TaskOp::Replaced,
                todos
                    .iter()
                    .map(|(content, _, status)| entry(None, Some(content), Some(status.clone())))
                    .collect(),
                0,
            ),
        ]
    }

    #[test]
    fn task_words_from_the_call_reach_the_list_inert_and_bounded() {
        let mut events = Vec::new();
        events.extend(create(1, "Задача 日本", "Делаю 日本"));
        let hostile = format!("evil\u{202E}txt.exe\u{7}{}", "x".repeat(10_000));
        events.extend(update(
            2,
            "1",
            TaskStatus::InProgress,
            json!({ "subject": hostile, "activeForm": "Работаю\u{2066}" }),
        ));
        events.extend(create(3, "Обычная задача", "Делаю"));
        let list = TaskList::build(&items(events), false);
        let task = &list.tasks()[0];
        assert!(
            !task.subject.contains('\u{202E}') && !task.subject.contains('\u{7}'),
            "a control reached the task: {:?}",
            &task.subject[..40]
        );
        assert!(
            task.subject.len() <= navak_core::event::MAX_TASK_TEXT_BYTES + 4,
            "{} bytes from the call's arguments",
            task.subject.len()
        );
        assert!(!task.doing().contains('\u{2066}'), "{:?}", task.doing());
        assert!(task.doing().starts_with("Работаю"));
        assert_eq!(list.tasks()[1].subject, "Обычная задача");
    }

    #[test]
    fn created_tasks_take_their_running_wording_from_the_call() {
        let mut events = vec![user("u", "сделай")];
        events.extend(create(1, "Прочитать ленту", "Читаю ленту"));
        events.extend(create(2, "Запустить тесты", "Запускаю тесты"));
        events.extend(update(
            3,
            "1",
            TaskStatus::InProgress,
            json!({ "taskId": "1", "status": "in_progress" }),
        ));
        let list = TaskList::build(&items(events), false);
        assert_eq!(list.len(), 2);
        assert_eq!(list.done(), 0);
        let current = list.current().map(Task::doing);
        assert_eq!(current, Some("Читаю ленту"));
        assert!(!list.is_incomplete());
        assert_eq!(&*list.tasks()[0].tool_use_id, "update-3");
    }

    #[test]
    fn updates_apply_in_order_and_deleted_tasks_leave() {
        let mut events = Vec::new();
        events.extend(create(1, "a", "doing a"));
        events.extend(create(2, "b", "doing b"));
        events.extend(create(3, "c", "doing c"));
        events.extend(update(4, "1", TaskStatus::Completed, json!({})));
        events.extend(update(5, "2", TaskStatus::Deleted, json!({})));
        events.extend(update(
            6,
            "3",
            TaskStatus::InProgress,
            json!({ "subject": "c, renamed", "activeForm": "renaming c" }),
        ));
        let list = TaskList::build(&items(events), false);
        let subjects: Vec<_> = list.tasks().iter().map(|t| t.subject.as_str()).collect();
        assert_eq!(subjects, ["a", "c, renamed"]);
        assert_eq!(list.done(), 1);
        assert_eq!(list.current().map(Task::doing), Some("renaming c"));
    }

    #[test]
    fn the_last_todo_write_replaces_the_whole_list() {
        let mut events = todo_write(
            1,
            &[
                ("old one", "", TaskStatus::Pending),
                ("old two", "", TaskStatus::Pending),
            ],
        );
        events.push(answer("a1", "ok"));
        events.extend(todo_write(
            2,
            &[
                ("Собрать", "Собираю", TaskStatus::Completed),
                ("Проверить", "Проверяю", TaskStatus::InProgress),
                ("Отправить", "Отправляю", TaskStatus::Pending),
            ],
        ));
        let list = TaskList::build(&items(events), true);
        assert_eq!(list.len(), 3);
        assert_eq!(list.done(), 1);
        assert_eq!(list.current().map(Task::doing), Some("Проверяю"));
        // A whole list was loaded: older history cannot change it.
        assert!(!list.is_incomplete());
    }

    #[test]
    fn an_update_of_an_unknown_task_marks_the_list_incomplete() {
        let mut events = create(1, "a", "");
        events.extend(update(2, "99", TaskStatus::Completed, json!({})));
        let list = TaskList::build(&items(events), false);
        assert_eq!(list.len(), 1);
        assert!(list.is_incomplete());
    }

    #[test]
    fn created_tasks_with_older_history_unloaded_are_incomplete() {
        let list = TaskList::build(&items(create(1, "a", "")), true);
        assert!(list.is_incomplete());
        let list = TaskList::build(&items(create(1, "a", "")), false);
        assert!(!list.is_incomplete());
    }

    #[test]
    fn tasks_the_engine_left_out_make_the_list_incomplete() {
        let tool = "todo";
        let events = vec![
            call("w", tool, "TodoWrite", json!({ "todos": [] })),
            tasks_result(
                tool,
                TaskOp::Replaced,
                vec![entry(None, Some("a"), Some(TaskStatus::Pending))],
                40,
            ),
        ];
        assert!(TaskList::build(&items(events), false).is_incomplete());
    }

    #[test]
    fn a_sub_agents_list_is_not_the_sessions() {
        let tool = "sub-todo";
        let mut events = vec![crate::feed::tests::message(
            Some("w"),
            vec![ContentBlock::ToolUse {
                tool_kind: None,
                canonical: None,
                id: tool.to_owned(),
                name: "TodoWrite".to_owned(),
                input: json!({}),
            }],
            Some("agent-call"),
        )];
        if let AgentEvent::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } = tasks_result(tool, TaskOp::Replaced, Vec::new(), 0)
        {
            events.push(AgentEvent::ToolResult {
                tool_kind: None,
                tool_use_id,
                content,
                is_error,
                parent_tool_use_id: Some("agent-call".to_owned()),
                id: None,
                truncated: None,
                images: Vec::new(),
                tasks: Some(Box::new(TaskReport {
                    op: TaskOp::Replaced,
                    tasks: vec![entry(None, Some("sub"), Some(TaskStatus::Pending))],
                    omitted: 0,
                })),
            });
        }
        assert!(TaskList::build(&items(events), false).is_empty());
    }

    #[test]
    fn an_unknown_operation_and_status_do_not_break_the_list() {
        let mut events = create(1, "a", "");
        events.push(tasks_result(
            "x",
            TaskOp::Other("merged".to_owned()),
            Vec::new(),
            0,
        ));
        events.extend(update(
            2,
            "1",
            TaskStatus::Other("blocked".to_owned()),
            json!({}),
        ));
        let list = TaskList::build(&items(events), false);
        assert_eq!(
            list.tasks()[0].state,
            TaskState::Other("blocked".to_owned())
        );
        assert!(!list.all_done());
    }

    fn ten_thousand_items() -> (Vec<FeedItem>, usize) {
        let mut events = Vec::with_capacity(10_000);
        let mut n = 0;
        while events.len() < 10_000 {
            events.push(user(&format!("q{n}"), "шаг"));
            events.extend(create(n, &format!("Задача {n}"), "Делаю"));
            events.extend(update(
                n + 100_000,
                &n.to_string(),
                TaskStatus::Completed,
                json!({}),
            ));
            events.push(answer(&format!("a{n}"), "готово"));
            n += 1;
        }
        (items(events), n)
    }

    #[test]
    fn ten_thousand_items_give_the_whole_list() {
        let (feed, n) = ten_thousand_items();
        let list = TaskList::build(&feed, false);
        assert_eq!(list.len(), n);
        assert!(list.all_done());
    }

    /// The list built again from scratch over 10,000 items must take less
    /// than a frame (16 ms); the best of five runs counts.
    /// `cargo test -p navak-app --release --lib feed::tasks::tests::measure_ -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement; run in release by hand"]
    fn measure_ten_thousand_items() {
        let (feed, n) = ten_thousand_items();
        let best = (0..5)
            .map(|_| {
                let started = Instant::now();
                let list = TaskList::build(&feed, false);
                let took = started.elapsed();
                assert_eq!(list.len(), n);
                took
            })
            .min()
            .unwrap_or_default();
        println!(
            "MEASURE tasks items={} tasks={n} build_us={}",
            feed.len(),
            best.as_micros()
        );
        assert!(
            best.as_millis() < 16,
            "10,000 items took {best:?}, more than a frame"
        );
    }
}
