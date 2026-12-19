//! Strings of the task strip, the turn line and the next-step button, in
//! both languages. They reach the view through [`crate::i18n::Strings::tasks`].

/// Strings of the task list and the turn line.
#[derive(Debug)]
pub struct TasksStrings {
    /// The strip's name for screen readers.
    pub label: &'static str,
    /// Before what the agent is doing now: «сейчас: …».
    pub now: &'static str,
    /// No task runs at the moment.
    pub idle: &'static str,
    /// Part of the list may be missing.
    pub incomplete: &'static str,
    /// What the list is missing, for the tooltip.
    pub incomplete_explained: &'static str,
    /// Tooltip of the strip: how to open and close the list.
    pub toggle: &'static str,
    /// Tool calls of a turn, as counts.
    pub calls: [&'static str; 3],
    /// Failed calls of a turn, as counts.
    pub errors: [&'static str; 3],
    /// Files a turn changed, as counts.
    pub files: [&'static str; 3],
    /// Tokens reported for a turn, as counts.
    pub tokens: [&'static str; 3],
    /// The turn's start is in history not loaded.
    pub partial: &'static str,
    /// Tooltip of the next-step button.
    pub suggestion_hint: &'static str,
    /// Status words, for screen readers and the probe: done, running,
    /// waiting.
    pub done: &'static str,
    /// A task being worked on.
    pub running: &'static str,
    /// A task not started.
    pub pending: &'static str,
}

/// English.
pub const TASKS_EN: TasksStrings = TasksStrings {
    label: "Tasks",
    now: "now:",
    idle: "nothing running",
    incomplete: "partial",
    incomplete_explained: "Part of the list may be in history that is not loaded",
    toggle: "Show or hide the tasks",
    calls: ["call", "calls", "calls"],
    errors: ["error", "errors", "errors"],
    files: ["file", "files", "files"],
    tokens: ["token", "tokens", "tokens"],
    partial: "partial",
    suggestion_hint: "Put it in the field: Tab or → in an empty field",
    done: "done",
    running: "running",
    pending: "waiting",
};

/// Russian.
pub const TASKS_RU: TasksStrings = TasksStrings {
    label: "Задачи",
    now: "сейчас:",
    idle: "ничего не идёт",
    incomplete: "неполный",
    incomplete_explained: "Часть списка может быть в истории, которая не загружена",
    toggle: "Показать или скрыть задачи",
    calls: ["вызов", "вызова", "вызовов"],
    errors: ["ошибка", "ошибки", "ошибок"],
    files: ["файл", "файла", "файлов"],
    tokens: ["токен", "токена", "токенов"],
    partial: "неполный",
    suggestion_hint: "В поле: Tab или → в пустом поле",
    done: "готово",
    running: "идёт",
    pending: "ждёт",
};
