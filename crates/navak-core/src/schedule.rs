//! Scheduled tasks and their runs, as stored and as carried over IPC.
//!
//! A task is a prompt that the engine sends to a new agent session at the times a cron
//! expression names. Every start time the engine handles leaves one [`ScheduleRun`]: run,
//! skipped with a reason, overlapped by a run still going, or stopped. The rules that
//! decide when (catch-up after sleep, daylight saving, overlap) live in `navak-schedule`;
//! the tables in `navak-store`; the tick in the engine.

use serde::{Deserialize, Serialize};

use crate::model::{AgentKind, SessionId, Timestamp};
use crate::provider::ProviderId;

/// Longest task name, in characters.
pub const MAX_TASK_NAME_CHARS: usize = 200;
/// Longest task description, in characters.
pub const MAX_TASK_DESCRIPTION_CHARS: usize = 2000;
/// Longest prompt, in bytes.
pub const MAX_TASK_PROMPT_BYTES: usize = 64 * 1024;
/// Most tasks the engine keeps.
pub const MAX_TASKS: usize = 500;
/// Default of [`ScheduledTask::catch_up_days`]: a week, as Claude Desktop does.
pub const DEFAULT_CATCH_UP_DAYS: u32 = 7;
/// Longest catch-up window, in days.
pub const MAX_CATCH_UP_DAYS: u32 = 30;
/// Longest time budget of one run: a day.
pub const MAX_RUN_SECS: u32 = 24 * 60 * 60;
/// Most turns one run may be given.
pub const MAX_RUN_TURNS: u32 = 10_000;

/// A scheduled task as stored.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTask {
    /// The task's key.
    pub id: i64,
    /// Name shown in the list.
    pub name: String,
    /// What the task is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The message sent to the agent at each start.
    pub prompt: String,
    /// Five-field cron expression; `None` until set (an imported task may lack one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// IANA time zone the expression is read in.
    pub time_zone: String,
    /// Folder the agent runs in; `None` until set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Agent CLI that runs the task.
    pub agent: AgentKind,
    /// Model alias or id; `None` for the engine's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The custom provider that runs the task; its runtime is `agent`. `None`: the
    /// built-in provider of `agent`. While it is not connected the task is skipped
    /// with [`RunReason::ProviderUnavailable`], never run on another provider.
    /// Added in protocol 1.33.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    /// Permission mode in the agent's vocabulary; `None` for the agent's normal mode,
    /// in which it asks before acting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Whether the task starts on its own.
    pub enabled: bool,
    /// Longest a run may take, in seconds; `None` for no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_run_secs: Option<u32>,
    /// Most agent turns (model requests) a run may take; `None` for no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// How many days back a missed start time is still caught up, once.
    pub catch_up_days: u32,
    /// The task came from Claude Desktop under this name and prompt hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_key: Option<ImportKey>,
    /// When it was created (Unix ms).
    pub created_at: Timestamp,
    /// When it last changed (Unix ms).
    pub updated_at: Timestamp,
}

impl std::fmt::Debug for ScheduledTask {
    // The prompt, the name and the folder are the user's: only sizes and settings show.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduledTask")
            .field("id", &self.id)
            .field("name_len", &self.name.len())
            .field("prompt_len", &self.prompt.len())
            .field("cron", &self.cron)
            .field("time_zone", &self.time_zone)
            .field("has_cwd", &self.cwd.is_some())
            .field("agent", &self.agent)
            .field("provider", &self.provider)
            .field("enabled", &self.enabled)
            .field("max_run_secs", &self.max_run_secs)
            .field("max_turns", &self.max_turns)
            .field("catch_up_days", &self.catch_up_days)
            .finish_non_exhaustive()
    }
}

/// How an imported task is recognised on a later import.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImportKey {
    /// The task's name in Claude Desktop.
    pub name: String,
    /// Lowercase hex SHA-256 of its prompt.
    pub prompt_sha256: String,
}

/// A task to create (no id) or to change (with an id), whole.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDraft {
    /// The task to change; absent to create one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// See [`ScheduledTask::name`].
    pub name: String,
    /// See [`ScheduledTask::description`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// See [`ScheduledTask::prompt`].
    pub prompt: String,
    /// See [`ScheduledTask::cron`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// See [`ScheduledTask::time_zone`].
    pub time_zone: String,
    /// See [`ScheduledTask::cwd`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// See [`ScheduledTask::agent`].
    pub agent: AgentKind,
    /// See [`ScheduledTask::model`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// See [`ScheduledTask::provider`]. An engine older than protocol 1.33 ignores it
    /// and would run the task on the built-in provider, so a client checks the
    /// version first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
    /// See [`ScheduledTask::permission_mode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// See [`ScheduledTask::enabled`].
    #[serde(default)]
    pub enabled: bool,
    /// See [`ScheduledTask::max_run_secs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_run_secs: Option<u32>,
    /// See [`ScheduledTask::max_turns`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// See [`ScheduledTask::catch_up_days`]; [`DEFAULT_CATCH_UP_DAYS`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up_days: Option<u32>,
}

impl std::fmt::Debug for TaskDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskDraft")
            .field("id", &self.id)
            .field("name_len", &self.name.len())
            .field("prompt_len", &self.prompt.len())
            .field("cron", &self.cron)
            .field("time_zone", &self.time_zone)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// Which limit a task breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TaskLimit {
    /// The name is empty or longer than [`MAX_TASK_NAME_CHARS`].
    #[error("the name must be 1 to {MAX_TASK_NAME_CHARS} characters")]
    Name,
    /// The description is longer than [`MAX_TASK_DESCRIPTION_CHARS`].
    #[error("the description is longer than {MAX_TASK_DESCRIPTION_CHARS} characters")]
    Description,
    /// The prompt is empty or longer than [`MAX_TASK_PROMPT_BYTES`].
    #[error("the prompt must be 1 to {MAX_TASK_PROMPT_BYTES} bytes and not blank")]
    Prompt,
    /// The time budget is zero or longer than [`MAX_RUN_SECS`].
    #[error("max_run_secs must be 1 to {MAX_RUN_SECS}")]
    RunSecs,
    /// The turn budget is zero or more than [`MAX_RUN_TURNS`].
    #[error("max_turns must be 1 to {MAX_RUN_TURNS}")]
    Turns,
    /// The catch-up window is longer than [`MAX_CATCH_UP_DAYS`].
    #[error("catch_up_days must be 0 to {MAX_CATCH_UP_DAYS}")]
    CatchUpDays,
    /// An enabled task needs a schedule and a folder.
    #[error("an enabled task needs a schedule and a folder")]
    EnabledIncomplete,
    /// A short text field (model, mode, time zone, cron, folder) is too long.
    #[error("a setting is longer than 1024 bytes")]
    Field,
}

impl TaskDraft {
    /// Checks the limits that need no schedule library: lengths and ranges.
    ///
    /// # Errors
    /// The first limit broken.
    pub fn check(&self) -> Result<(), TaskLimit> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > MAX_TASK_NAME_CHARS {
            return Err(TaskLimit::Name);
        }
        if self
            .description
            .as_ref()
            .is_some_and(|d| d.chars().count() > MAX_TASK_DESCRIPTION_CHARS)
        {
            return Err(TaskLimit::Description);
        }
        if self.prompt.trim().is_empty() || self.prompt.len() > MAX_TASK_PROMPT_BYTES {
            return Err(TaskLimit::Prompt);
        }
        if self
            .max_run_secs
            .is_some_and(|s| s == 0 || s > MAX_RUN_SECS)
        {
            return Err(TaskLimit::RunSecs);
        }
        if self.max_turns.is_some_and(|t| t == 0 || t > MAX_RUN_TURNS) {
            return Err(TaskLimit::Turns);
        }
        if self.catch_up_days.is_some_and(|d| d > MAX_CATCH_UP_DAYS) {
            return Err(TaskLimit::CatchUpDays);
        }
        let short = [
            self.cron.as_deref(),
            self.cwd.as_deref(),
            self.model.as_deref(),
            self.permission_mode.as_deref(),
            Some(self.time_zone.as_str()),
        ];
        if short.iter().flatten().any(|s| s.len() > 1024) {
            return Err(TaskLimit::Field);
        }
        if self.enabled && (self.cron.is_none() || self.cwd.is_none()) {
            return Err(TaskLimit::EnabledIncomplete);
        }
        Ok(())
    }
}

/// What became of one start time of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// The run's session works on the prompt.
    Running,
    /// The agent finished the prompt.
    Done,
    /// The run could not start, or its turn failed.
    Failed,
    /// The start time passed without a run; [`ScheduleRun::reason`] says why.
    Skipped,
    /// A run still going on from an earlier start time took its place.
    Overlapped,
    /// The run was stopped before the agent finished: a budget ran out, the engine
    /// stopped, someone interrupted it or deleted its session.
    Interrupted,
    /// A status of a later engine.
    #[serde(other)]
    Other,
}

impl RunStatus {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Overlapped => "overlapped",
            Self::Interrupted => "interrupted",
            Self::Other => "other",
        }
    }

    /// Reads a stored name; an unknown one is [`Self::Other`].
    pub fn parse(text: &str) -> Self {
        [
            Self::Running,
            Self::Done,
            Self::Failed,
            Self::Skipped,
            Self::Overlapped,
            Self::Interrupted,
        ]
        .into_iter()
        .find(|s| s.as_str() == text)
        .unwrap_or(Self::Other)
    }
}

/// Why a run was skipped, stopped or failed, or how it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunReason {
    /// Started at its time.
    OnTime,
    /// Started late, for a start time missed while the computer slept or Navak was off.
    CatchUp,
    /// Started by hand (`schedule.run_now`).
    Manual,
    /// Missed while Navak was not running; a later missed time was caught up instead.
    Missed,
    /// Missed, and older than the task's catch-up window.
    OutsideCatchUpWindow,
    /// Several start times came due at once; the latest ran.
    Superseded,
    /// The run of an earlier start time was still going.
    PreviousRunActive,
    /// The agent session could not be created or the prompt not sent.
    StartFailed,
    /// The run took longer than its time budget.
    TimeBudget,
    /// The run took more turns than its budget.
    TurnBudget,
    /// The engine stopped while the run was going.
    EngineStopped,
    /// Someone interrupted the turn.
    UserInterrupted,
    /// The run's session was deleted.
    SessionDeleted,
    /// The agent's turn failed.
    TurnFailed,
    /// The task's provider was not connected (removed, no key, signed out); the run was
    /// skipped rather than sent to another provider. Added in protocol 1.33.
    ProviderUnavailable,
    /// The run used more of the agent's five-hour limit than its budget allows. Added in
    /// protocol 1.40.
    LimitBudget,
    /// A reason of a later engine.
    #[serde(other)]
    Other,
}

impl RunReason {
    const ALL: [Self; 16] = [
        Self::OnTime,
        Self::CatchUp,
        Self::Manual,
        Self::Missed,
        Self::OutsideCatchUpWindow,
        Self::Superseded,
        Self::PreviousRunActive,
        Self::StartFailed,
        Self::TimeBudget,
        Self::TurnBudget,
        Self::EngineStopped,
        Self::UserInterrupted,
        Self::SessionDeleted,
        Self::TurnFailed,
        Self::ProviderUnavailable,
        Self::LimitBudget,
    ];

    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnTime => "on_time",
            Self::CatchUp => "catch_up",
            Self::Manual => "manual",
            Self::Missed => "missed",
            Self::OutsideCatchUpWindow => "outside_catch_up_window",
            Self::Superseded => "superseded",
            Self::PreviousRunActive => "previous_run_active",
            Self::StartFailed => "start_failed",
            Self::TimeBudget => "time_budget",
            Self::TurnBudget => "turn_budget",
            Self::EngineStopped => "engine_stopped",
            Self::UserInterrupted => "user_interrupted",
            Self::SessionDeleted => "session_deleted",
            Self::TurnFailed => "turn_failed",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::LimitBudget => "limit_budget",
            Self::Other => "other",
        }
    }

    /// Reads a stored name; an unknown one is [`Self::Other`].
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|r| r.as_str() == text)
            .unwrap_or(Self::Other)
    }
}

/// One start time of a task and what became of it.
///
/// A task has at most one run per start time (`slot`): the database refuses a second,
/// so no restart of the engine can start the same start time twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRun {
    /// The run's key.
    pub id: i64,
    /// The task.
    pub task_id: i64,
    /// The start time it stands for (Unix ms); for a manual run, when it was asked.
    pub slot: Timestamp,
    /// For skipped start times recorded as one group: the last of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slot: Option<Timestamp>,
    /// How many start times the row stands for: 1, or the size of a skipped group.
    pub slot_count: u32,
    /// What became of it.
    pub status: RunStatus,
    /// How it started, or why it was skipped, stopped or failed.
    pub reason: RunReason,
    /// When the run started (Unix ms); absent for skipped start times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// When it ended or was recorded as skipped (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// The agent session of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> TaskDraft {
        TaskDraft {
            id: None,
            name: "report".to_owned(),
            description: None,
            prompt: "write the report".to_owned(),
            cron: Some("0 9 * * 1-5".to_owned()),
            time_zone: "Asia/Yerevan".to_owned(),
            cwd: Some(r"C:\p".to_owned()),
            agent: AgentKind::Claude,
            model: None,
            provider: None,
            permission_mode: None,
            enabled: true,
            max_run_secs: Some(600),
            max_turns: None,
            catch_up_days: None,
        }
    }

    #[test]
    fn a_complete_draft_should_pass_and_broken_ones_should_name_the_limit() {
        let blank = TaskDraft {
            prompt: "  ".to_owned(),
            ..draft()
        };
        let no_cwd = TaskDraft {
            cwd: None,
            ..draft()
        };
        let no_cwd_off = TaskDraft {
            cwd: None,
            enabled: false,
            ..draft()
        };
        let zero_budget = TaskDraft {
            max_run_secs: Some(0),
            ..draft()
        };

        assert_eq!(
            [
                draft().check(),
                blank.check(),
                no_cwd.check(),
                no_cwd_off.check(),
                zero_budget.check()
            ],
            [
                Ok(()),
                Err(TaskLimit::Prompt),
                Err(TaskLimit::EnabledIncomplete),
                Ok(()),
                Err(TaskLimit::RunSecs)
            ]
        );
    }

    #[test]
    fn names_should_match_serde_and_unknown_ones_should_read_as_other() {
        for reason in RunReason::ALL {
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                serde_json::Value::from(reason.as_str())
            );
            assert_eq!(RunReason::parse(reason.as_str()), reason);
        }
        let later: RunStatus = serde_json::from_value(serde_json::json!("paused")).unwrap();
        assert_eq!(
            (later, RunStatus::parse("paused")),
            (RunStatus::Other, RunStatus::Other)
        );
    }

    #[test]
    fn debug_should_not_show_the_prompt() {
        let text = format!("{:?}", draft());
        assert!(!text.contains("write the report"), "{text}");
    }
}
