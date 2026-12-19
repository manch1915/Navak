//! The card that creates or changes a scheduled task, without GPUI: the
//! fields as typed, their checks, the schedule read back in words, and the
//! [`TaskDraft`] that goes to `schedule.save`.
//!
//! The window never picks a permission mode: a task saved here runs in the
//! agent's usual mode, which asks before acting. A stored mode (one an older
//! client or a hand edit set) is dropped on save, and the card says so.

use navak_core::model::{AgentKind, Timestamp};
use navak_core::provider::ProviderId;
use navak_core::schedule::{
    DEFAULT_CATCH_UP_DAYS, MAX_RUN_SECS, MAX_RUN_TURNS, MAX_TASK_NAME_CHARS, MAX_TASK_PROMPT_BYTES,
    ScheduledTask, TaskDraft,
};
use navak_schedule::{Lang, Schedule, ScheduleError};

/// Longest a short setting (folder, model, schedule) may be, as the engine
/// counts it.
pub const MAX_FIELD_BYTES: usize = 1024;

/// Longest a run may take, in minutes, as the form asks for it.
pub const MAX_RUN_MINUTES: u32 = MAX_RUN_SECS / 60;

/// A field of the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The task's name.
    Name,
    /// What the agent is told.
    Prompt,
    /// The cron expression.
    Cron,
    /// The folder the agent works in.
    Cwd,
    /// The model; empty is the agent's own choice.
    Model,
    /// Time budget in minutes; empty is none.
    Minutes,
    /// Turn budget; empty is none.
    Turns,
}

/// What is wrong with a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldProblem {
    /// Required and empty.
    Empty,
    /// Longer than the engine keeps: at most this many (characters for the
    /// name, bytes otherwise).
    TooLong(usize),
    /// A cron expression needs five fields; it has this many.
    CronFields(usize),
    /// A cron field is not valid; the parser's words follow.
    CronInvalid(String),
    /// The task's time zone is not one this computer knows.
    TimeZone(String),
    /// A folder must be a full path, such as `C:\Projects\site`.
    NotAbsolute,
    /// Not a whole number.
    NotNumber,
    /// A number outside `min..=max`.
    OutOfRange {
        /// Smallest allowed.
        min: u32,
        /// Largest allowed.
        max: u32,
    },
    /// An enabled task needs a schedule and a folder.
    NeededToEnable,
    /// A limit of the engine's tasks, in its own words.
    Limit(String),
}

/// The schedule field read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CronPreview {
    /// Nothing typed: the task starts only by hand.
    Empty,
    /// A valid schedule.
    Valid {
        /// In words, in the window's language.
        words: String,
        /// The next start after now (Unix ms), if there is one.
        next: Option<Timestamp>,
    },
    /// Not a schedule.
    Invalid(FieldProblem),
}

/// Reads `cron` in `time_zone`.
///
/// # Errors
/// What is wrong with it, in [`FieldProblem`] terms.
pub fn parse_cron(cron: &str, time_zone: &str) -> Result<Schedule, FieldProblem> {
    if cron.len() > MAX_FIELD_BYTES {
        return Err(FieldProblem::TooLong(MAX_FIELD_BYTES));
    }
    Schedule::parse(cron, time_zone).map_err(|error| match error {
        ScheduleError::FieldCount { found, .. } => FieldProblem::CronFields(found),
        ScheduleError::Expression { source, .. } => FieldProblem::CronInvalid(source.to_string()),
        ScheduleError::UnknownTimeZone { name } => FieldProblem::TimeZone(name),
        other => FieldProblem::CronInvalid(other.to_string()),
    })
}

/// The schedule `cron` in words with its next start after `now_ms`.
pub fn preview(cron: &str, time_zone: &str, now_ms: Timestamp, lang: Lang) -> CronPreview {
    if cron.trim().is_empty() {
        return CronPreview::Empty;
    }
    match parse_cron(cron, time_zone) {
        Ok(schedule) => CronPreview::Valid {
            words: schedule.describe(lang),
            next: navak_schedule::Timestamp::from_millisecond(now_ms)
                .ok()
                .and_then(|now| schedule.next_after(now))
                .map(|next| next.as_millisecond()),
        },
        Err(problem) => CronPreview::Invalid(problem),
    }
}

/// This computer's time zone by its IANA name, or `UTC` when it has none.
pub fn local_time_zone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

/// The card's fields as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskForm {
    /// The task being changed; `None` creates one.
    pub id: Option<i64>,
    /// The name.
    pub name: String,
    /// The prompt.
    pub prompt: String,
    /// The cron expression; empty is "by hand only".
    pub cron: String,
    /// The folder.
    pub cwd: String,
    /// The agent.
    pub agent: AgentKind,
    /// The selected custom account. A built-in sign-in is stored as `None`.
    pub provider: Option<ProviderId>,
    /// The model; empty leaves the agent's choice.
    pub model: String,
    /// Time budget in minutes; empty is none.
    pub minutes: String,
    /// Turn budget; empty is none.
    pub turns: String,
    /// Starts on its own once saved.
    pub enabled: bool,
    /// The zone the schedule is read in: the task's own, or this computer's
    /// for a new task.
    pub time_zone: String,
    /// A mode the stored task had, which saving here drops.
    pub dropped_mode: Option<String>,
    /// Save was pressed: every problem shows, not only those of the
    /// schedule.
    pub tried: bool,
    /// `schedule.save` went; no answer yet.
    pub saving: bool,
    description: Option<String>,
    catch_up_days: Option<u32>,
    stored_secs: Option<u32>,
}

impl TaskForm {
    /// An empty card for a new task in `time_zone`, in `cwd` when one is
    /// known.
    pub fn new(time_zone: impl Into<String>, cwd: Option<String>) -> Self {
        Self {
            id: None,
            name: String::new(),
            prompt: String::new(),
            cron: String::new(),
            cwd: cwd.unwrap_or_default(),
            agent: AgentKind::Claude,
            provider: None,
            model: String::new(),
            minutes: String::new(),
            turns: String::new(),
            enabled: true,
            time_zone: time_zone.into(),
            dropped_mode: None,
            tried: false,
            saving: false,
            description: None,
            catch_up_days: Some(DEFAULT_CATCH_UP_DAYS),
            stored_secs: None,
        }
    }

    /// The card of a stored task. Everything the card does not show (the
    /// description, the catch-up window, the exact seconds of the budget)
    /// goes back unchanged.
    pub fn from_task(task: &ScheduledTask) -> Self {
        Self {
            id: Some(task.id),
            name: task.name.clone(),
            prompt: task.prompt.clone(),
            cron: task.cron.clone().unwrap_or_default(),
            cwd: task.cwd.clone().unwrap_or_default(),
            agent: task.agent,
            provider: task.provider.clone(),
            model: task.model.clone().unwrap_or_default(),
            minutes: task
                .max_run_secs
                .map(|secs| secs.div_ceil(60).to_string())
                .unwrap_or_default(),
            turns: task.max_turns.map(|t| t.to_string()).unwrap_or_default(),
            enabled: task.enabled,
            time_zone: task.time_zone.clone(),
            dropped_mode: task.permission_mode.clone(),
            tried: false,
            saving: false,
            description: task.description.clone(),
            catch_up_days: Some(task.catch_up_days),
            stored_secs: task.max_run_secs,
        }
    }

    /// Sets a text field.
    pub fn set(&mut self, field: Field, value: &str) {
        let slot = match field {
            Field::Name => &mut self.name,
            Field::Prompt => &mut self.prompt,
            Field::Cron => &mut self.cron,
            Field::Cwd => &mut self.cwd,
            Field::Model => &mut self.model,
            Field::Minutes => &mut self.minutes,
            Field::Turns => &mut self.turns,
        };
        value.clone_into(slot);
    }

    /// A text field as typed.
    pub fn get(&self, field: Field) -> &str {
        match field {
            Field::Name => &self.name,
            Field::Prompt => &self.prompt,
            Field::Cron => &self.cron,
            Field::Cwd => &self.cwd,
            Field::Model => &self.model,
            Field::Minutes => &self.minutes,
            Field::Turns => &self.turns,
        }
    }

    /// The schedule read back.
    pub fn preview(&self, now_ms: Timestamp, lang: Lang) -> CronPreview {
        preview(&self.cron, &self.time_zone, now_ms, lang)
    }

    /// Every problem, field by field, in the card's order.
    pub fn problems(&self) -> Vec<(Field, FieldProblem)> {
        let mut out = Vec::new();
        let name = self.name.trim();
        if name.is_empty() {
            out.push((Field::Name, FieldProblem::Empty));
        } else if name.chars().count() > MAX_TASK_NAME_CHARS {
            out.push((Field::Name, FieldProblem::TooLong(MAX_TASK_NAME_CHARS)));
        }
        if self.prompt.trim().is_empty() {
            out.push((Field::Prompt, FieldProblem::Empty));
        } else if self.prompt.len() > MAX_TASK_PROMPT_BYTES {
            out.push((Field::Prompt, FieldProblem::TooLong(MAX_TASK_PROMPT_BYTES)));
        }
        let cron = self.cron.trim();
        if cron.is_empty() {
            if self.enabled {
                out.push((Field::Cron, FieldProblem::NeededToEnable));
            }
        } else if let Err(problem) = parse_cron(cron, &self.time_zone) {
            out.push((Field::Cron, problem));
        }
        let cwd = self.cwd.trim();
        if cwd.is_empty() {
            if self.enabled {
                out.push((Field::Cwd, FieldProblem::NeededToEnable));
            }
        } else if cwd.len() > MAX_FIELD_BYTES {
            out.push((Field::Cwd, FieldProblem::TooLong(MAX_FIELD_BYTES)));
        } else if !std::path::Path::new(cwd).is_absolute() {
            out.push((Field::Cwd, FieldProblem::NotAbsolute));
        }
        if self.model.trim().len() > MAX_FIELD_BYTES {
            out.push((Field::Model, FieldProblem::TooLong(MAX_FIELD_BYTES)));
        }
        if let Err(problem) = number(&self.minutes, MAX_RUN_MINUTES) {
            out.push((Field::Minutes, problem));
        }
        if let Err(problem) = number(&self.turns, MAX_RUN_TURNS) {
            out.push((Field::Turns, problem));
        }
        out
    }

    /// The problem of `field` the card shows now: the schedule's at once,
    /// the others once save was pressed.
    pub fn shown_problem(&self, field: Field) -> Option<FieldProblem> {
        if !self.tried && field != Field::Cron {
            return None;
        }
        self.problems()
            .into_iter()
            .find(|(at, problem)| {
                *at == field && (self.tried || *problem != FieldProblem::NeededToEnable)
            })
            .map(|(_, problem)| problem)
    }

    /// The task as `schedule.save` takes it.
    ///
    /// # Errors
    /// Every problem of the card, when there is one.
    pub fn draft(&self) -> Result<TaskDraft, Vec<(Field, FieldProblem)>> {
        let problems = self.problems();
        if !problems.is_empty() {
            return Err(problems);
        }
        let minutes = number(&self.minutes, MAX_RUN_MINUTES).ok().flatten();
        // The same minutes as stored keep the stored seconds exactly.
        let max_run_secs = match (minutes, self.stored_secs) {
            (Some(m), Some(secs)) if secs.div_ceil(60) == m => Some(secs),
            (Some(m), _) => Some(m.saturating_mul(60).min(MAX_RUN_SECS)),
            (None, _) => None,
        };
        let draft = TaskDraft {
            provider: self.provider.clone(),
            id: self.id,
            name: self.name.trim().to_owned(),
            description: self.description.clone(),
            prompt: self.prompt.clone(),
            cron: some(&self.cron),
            time_zone: self.time_zone.clone(),
            cwd: some(&self.cwd),
            agent: self.agent,
            model: some(&self.model),
            permission_mode: None,
            enabled: self.enabled,
            max_run_secs,
            max_turns: number(&self.turns, MAX_RUN_TURNS).ok().flatten(),
            catch_up_days: self.catch_up_days,
        };
        // The engine checks the same limits; a draft that breaks one is never
        // sent, whatever the card above missed.
        draft.check().map_err(|limit| {
            use navak_core::schedule::TaskLimit;
            let field = match limit {
                TaskLimit::Prompt => Field::Prompt,
                TaskLimit::RunSecs => Field::Minutes,
                TaskLimit::Turns => Field::Turns,
                TaskLimit::EnabledIncomplete => Field::Cron,
                TaskLimit::Field => Field::Model,
                _ => Field::Name,
            };
            vec![(field, FieldProblem::Limit(limit.to_string()))]
        })?;
        Ok(draft)
    }
}

fn some(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// An optional whole number from 1 to `max`.
fn number(text: &str, max: u32) -> Result<Option<u32>, FieldProblem> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(FieldProblem::NotNumber);
    }
    match text.parse::<u32>() {
        Ok(n) if (1..=max).contains(&n) => Ok(Some(n)),
        _ => Err(FieldProblem::OutOfRange { min: 1, max }),
    }
}
