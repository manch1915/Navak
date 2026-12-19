//! Tasks that run on a schedule: `schedule.*`, added in protocol 1.24.
//!
//! A client lists tasks (`schedule.list`), reads one with its latest runs
//! (`schedule.get`), creates or changes one whole (`schedule.save`), deletes one
//! (`schedule.delete`), switches one on or off (`schedule.set_enabled`), starts one now
//! (`schedule.run_now`) and pages through runs (`schedule.runs`). Claude Desktop's tasks
//! are shown with `schedule.import_preview` and moved with `schedule.import`; an
//! imported task always comes in switched off.
//!
//! `schedule.changed` follows every change of a task, `schedule.run` every run recorded
//! or changed. Both are engine-wide events.

use navak_core::model::Timestamp;
pub use navak_core::schedule::{
    DEFAULT_CATCH_UP_DAYS, ImportKey, MAX_CATCH_UP_DAYS, MAX_RUN_SECS, MAX_RUN_TURNS,
    MAX_TASK_DESCRIPTION_CHARS, MAX_TASK_NAME_CHARS, MAX_TASK_PROMPT_BYTES, MAX_TASKS, RunReason,
    RunStatus, ScheduleRun, ScheduledTask, TaskDraft,
};
use serde::{Deserialize, Serialize};

/// Runs `schedule.runs` returns when the client names no limit.
pub const DEFAULT_SCHEDULE_RUNS_LIMIT: u32 = 50;
/// Most runs `schedule.runs` returns.
pub const MAX_SCHEDULE_RUNS_LIMIT: u32 = 200;
/// Runs `schedule.get` returns with the task.
pub const SCHEDULE_GET_RUNS: u32 = 20;

/// A schedule in words, in both languages of the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleWhen {
    /// In Russian, such as `каждый будний день в 09:00`.
    pub ru: String,
    /// In English, such as `every weekday at 09:00`.
    pub en: String,
}

/// A task with what the engine knows about it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTaskView {
    /// The task as stored.
    pub task: ScheduledTask,
    /// The schedule in words; absent without a schedule or when it cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ScheduleWhen>,
    /// The next start time (Unix ms) of an enabled task; absent when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<Timestamp>,
    /// A run of the task is going now.
    #[serde(default)]
    pub running: bool,
    /// Why the stored schedule cannot be used (an expression or a time zone this engine
    /// does not accept); the task does not start while this is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The task's newest run, whatever its status; absent when it never ran. Added in
    /// protocol 1.28.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<ScheduleRun>,
}

/// Result of `schedule.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTaskList {
    /// Every task, oldest first.
    pub tasks: Vec<ScheduleTaskView>,
    /// Whether tasks start on their own (`[schedule] enabled`); off, they start only by
    /// hand.
    pub scheduler_enabled: bool,
}

/// Names a task: parameters of `schedule.get`, `schedule.delete` and `schedule.run_now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTaskRef {
    /// The task.
    pub id: i64,
}

/// Result of `schedule.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleTaskDetail {
    /// The task.
    pub task: ScheduleTaskView,
    /// Its latest runs, newest first; at most [`SCHEDULE_GET_RUNS`].
    pub runs: Vec<ScheduleRun>,
}

/// Parameters of `schedule.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveScheduleTask {
    /// The task, whole; with an id it replaces that task.
    pub task: TaskDraft,
}

/// Parameters of `schedule.set_enabled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetScheduleEnabled {
    /// The task.
    pub id: i64,
    /// On or off. Switching on does not catch up the time the task was off.
    pub enabled: bool,
}

/// Parameters of `schedule.runs`; every filter is optional.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRunsQuery {
    /// Only runs of this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<i64>,
    /// The next page: [`ScheduleRunPage::next_before`] of the previous one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<i64>,
    /// Most runs, newest first; [`DEFAULT_SCHEDULE_RUNS_LIMIT`] when absent, at most
    /// [`MAX_SCHEDULE_RUNS_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Result of `schedule.runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRunPage {
    /// Runs, newest first.
    pub runs: Vec<ScheduleRun>,
    /// Where the next page starts; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<i64>,
}

/// Where the schedules of Claude Desktop's tasks came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportScheduleSource {
    /// Claude Desktop's record of schedules was not found: set each schedule by hand.
    NotFound,
    /// Claude Desktop's own files, in a format that is not documented and may change.
    Undocumented,
    /// A source of a later engine.
    #[serde(other)]
    Other,
}

/// One task of Claude Desktop, as `schedule.import_preview` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCandidateView {
    /// The task's folder name, Claude Desktop's id for it; `schedule.import` names it.
    pub folder: String,
    /// The task's name.
    pub name: String,
    /// Its description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its prompt.
    pub prompt: String,
    /// Its schedule, when found and valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// The folder it runs in, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// It was on in Claude Desktop. It still comes in switched off.
    #[serde(default)]
    pub enabled_in_desktop: bool,
    /// What was missing or guessed, as snake_case names (`schedule_not_found`,
    /// `cwd_not_found`, `undocumented_source` and others).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Something must be set by hand before the task can run as it did in Claude Desktop.
    #[serde(default)]
    pub needs_manual_setup: bool,
    /// A task with the same name and prompt was imported before.
    #[serde(default)]
    pub already_imported: bool,
}

/// A folder of Claude Desktop's tasks that was not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSkippedView {
    /// The folder name.
    pub folder: String,
    /// Why, as a snake_case name (`link`, `no_task_file`, `too_large`, `not_text`,
    /// `bad_name`, `unreadable`).
    pub reason: String,
}

/// Result of `schedule.import_preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleImportPreview {
    /// Tasks that can be imported, by folder name.
    pub candidates: Vec<ImportCandidateView>,
    /// Folders that were not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<ImportSkippedView>,
    /// Folders not looked at because there were too many.
    #[serde(default)]
    pub over_limit: u32,
    /// Where schedules came from.
    pub schedule_source: ImportScheduleSource,
    /// The time zone imported schedules are read in: this computer's.
    pub time_zone: String,
}

/// Parameters of `schedule.import`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSchedule {
    /// Folder names of the tasks to import; empty imports every task not imported before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// Result of `schedule.import`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleImported {
    /// Tasks created, all switched off.
    pub created: Vec<ScheduleTaskView>,
    /// Folders whose task was imported before; nothing was created for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_imported: Vec<String>,
    /// Named folders that hold no readable task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_found: Vec<String>,
    /// Folders whose task breaks a limit of Navak's tasks (an empty prompt, a name too
    /// long), or fell beyond the selected-folder limit. Nothing was created for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}
