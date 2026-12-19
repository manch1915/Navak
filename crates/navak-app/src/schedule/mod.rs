//! Scheduled tasks (protocol 1.24, `schedule.*`), without GPUI: what is
//! planned, what ran, what was skipped, and the move of Claude Desktop's
//! tasks.
//!
//! What the panel holds:
//!
//! - every task (`schedule.list`) with the last run of each: from the task's
//!   own `last_run` (protocol 1.28), or with an older engine from the newest
//!   page of runs (`schedule.runs`);
//! - for the task under the cursor its history (`schedule.get`, then
//!   `schedule.runs` page by page);
//! - the card that creates or changes a task ([`form::TaskForm`]);
//! - the preview of Claude Desktop's tasks with the ones picked to move.
//!
//! `schedule.changed` and `schedule.run` keep it current without polling;
//! with 1.28 a run also brings its task's next start, and an older engine's
//! run that passed the stored next start makes the list be read again.
//! Deleting a task takes a second press of the same key within
//! [`ARM_TIMEOUT`]; anything else in between, or a held key, drops it. An
//! engine older than 1.24 has no scheduler: the client refuses the call
//! without sending it and the panel says why.

pub mod form;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;
pub mod words;

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use navak_core::model::{AgentKind, SessionId};
use navak_core::provider::{ProviderId, ProviderStatus};
use navak_ipc::{
    ClientError, ErrorCode, Event, ImportSchedule, MAX_SCHEDULE_RUNS_LIMIT, RunStatus,
    ScheduleImportPreview, ScheduleImported, ScheduleRun, ScheduleRunsQuery, ScheduleTaskView,
    SetScheduleEnabled,
};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};
pub use crate::switches::ARM_TIMEOUT;
use form::{Field, FieldProblem, TaskForm};

/// Requests of the scheduled tasks are numbered from here: inside the
/// outbox's old range, far above any id the outbox reaches, below the
/// terminal panel's.
pub const SCHEDULE_REQUESTS: u64 = crate::outbox::OUTBOX_REQUESTS + (1 << 50);

/// Runs of one task read a page at a time.
pub const RUNS_PAGE: u32 = 50;

/// Longest refusal of the engine the panel repeats, in characters.
const REFUSAL_CHARS: usize = 300;

/// Why a `schedule.*` call was refused, by the codes of protocol 1.24.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleRefusal {
    /// The engine is older than 1.24: it has no scheduled tasks.
    Unsupported,
    /// No such task (`not_found`): deleted elsewhere.
    Gone,
    /// A run of the task is going (`conflict`): it cannot be deleted or
    /// started again now.
    Busy,
    /// As many tasks exist as the engine keeps (`limit_reached`).
    Limit,
    /// The engine refused the task (`bad_request`), in its own words.
    Refused(String),
}

/// A refusal of a `schedule.*` call the panel tells apart, or `None`.
pub(crate) fn refusal(error: &ClientError) -> Option<ScheduleRefusal> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some(ScheduleRefusal::Unsupported),
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => Some(ScheduleRefusal::Unsupported),
            ErrorCode::NotFound => Some(ScheduleRefusal::Gone),
            ErrorCode::Conflict => Some(ScheduleRefusal::Busy),
            ErrorCode::LimitReached => Some(ScheduleRefusal::Limit),
            ErrorCode::BadRequest => Some(ScheduleRefusal::Refused(
                crate::outbox::visible(&refused.message)
                    .chars()
                    .take(REFUSAL_CHARS)
                    .collect(),
            )),
            _ => None,
        },
        _ => None,
    }
}

/// What the panel says went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine refused for a reason told apart.
    Refused(ScheduleRefusal),
    /// The call did not go or failed otherwise.
    Failed(ActionError),
}

/// What the panel says went right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The task was saved.
    Saved,
    /// The task was deleted.
    Deleted,
    /// A run started by hand.
    Started,
    /// Claude Desktop's tasks came in, switched off.
    Imported {
        /// Tasks created.
        created: usize,
        /// Moved before; nothing created for them.
        already: usize,
        /// Refused by a limit, or no longer readable.
        refused: usize,
    },
}

/// What the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The tasks with the card of the one under the cursor.
    List,
    /// The card that creates or changes a task.
    Form,
    /// The preview of Claude Desktop's tasks.
    Import,
}

/// The runs of the task under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    /// The task.
    pub task_id: i64,
    /// Runs read so far, newest first.
    pub runs: Vec<ScheduleRun>,
    /// The first page came.
    pub read: bool,
    /// Where the next page starts.
    pub next_before: Option<i64>,
    /// The run under the history's cursor.
    pub cursor: usize,
}

/// Claude Desktop's tasks as the preview shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportPick {
    /// The preview, once read.
    pub preview: Option<ScheduleImportPreview>,
    /// Folders picked to move.
    pub picked: BTreeSet<String>,
    /// The row under the cursor.
    pub cursor: usize,
    /// `schedule.import` went; no answer yet.
    pub importing: bool,
    /// What the move did, once it answered.
    pub result: Option<ScheduleImported>,
}

impl ImportPick {
    /// Whether the candidate in `folder` is picked.
    pub fn is_picked(&self, folder: &str) -> bool {
        self.picked.contains(folder)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Providers,
    Agents,
    Models(AgentKind),
    List,
    Latest,
    Get(i64),
    Runs(i64),
    Save,
    Delete(i64),
    Enable(i64),
    RunNow(i64),
    Preview,
    Import,
}

/// The panel. See the module documentation.
#[derive(Debug)]
pub struct SchedulePanel {
    providers: Option<Box<navak_ipc::ProviderList>>,
    agents: Vec<navak_ipc::AgentInfo>,
    legacy: bool,
    pick_default: bool,
    models: Option<Box<navak_ipc::ModelList>>,
    open: bool,
    unsupported: bool,
    read: bool,
    scheduler_enabled: bool,
    tasks: Vec<ScheduleTaskView>,
    latest: HashMap<i64, ScheduleRun>,
    cursor: usize,
    history: Option<History>,
    screen: Screen,
    form: Option<TaskForm>,
    import: Option<ImportPick>,
    armed_delete: Option<(i64, Instant)>,
    problem: Option<Problem>,
    notice: Option<Notice>,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
    /// The engine speaks 1.28: a task carries its last run, a run its
    /// task's next start, and both events reach the window without a feed.
    engine_events: bool,
}

impl Default for SchedulePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl SchedulePanel {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self {
            providers: None,
            agents: Vec::new(),
            legacy: false,
            pick_default: false,
            models: None,
            open: false,
            unsupported: false,
            read: false,
            scheduler_enabled: true,
            tasks: Vec::new(),
            latest: HashMap::new(),
            cursor: 0,
            history: None,
            screen: Screen::List,
            form: None,
            import: None,
            armed_delete: None,
            problem: None,
            notice: None,
            asked: Vec::new(),
            next_request: 0,
            engine_events: false,
        }
    }

    /// Whether the engine speaks 1.28 (`engine.subscribe` answered): the
    /// last run comes with each task (`last_run`) and the next start with
    /// each run (`next_run_at`), so neither the newest runs of all tasks nor
    /// the list after a run are read again.
    pub fn set_engine_events(&mut self, on: bool) {
        self.engine_events = on;
    }

    /// Whether a request is the panel's.
    pub fn owns(request: RequestId) -> bool {
        (SCHEDULE_REQUESTS..crate::history_search::SEARCH_REQUESTS).contains(&request.0)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::ScheduleChanged { .. }
                | Event::ScheduleRun { .. }
                | Event::ProvidersChanged { .. }
                | Event::ProvidersRemoved { .. }
        )
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(SCHEDULE_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    fn asking(&self, asked: &Asked) -> bool {
        self.asked.iter().any(|(_, a)| a == asked)
    }

    fn ask_once(&mut self, op: PanelOp, asked: Asked) -> Option<PanelRequest> {
        (!self.asking(&asked)).then(|| self.ask(op, asked))
    }

    // --- Reading -------------------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The engine is older than 1.24.
    pub fn unsupported(&self) -> bool {
        self.unsupported
    }

    /// Whether the list has been read.
    pub fn read(&self) -> bool {
        self.read
    }

    /// Whether tasks start on their own (`[schedule] enabled`).
    pub fn scheduler_enabled(&self) -> bool {
        self.scheduler_enabled
    }

    /// Every task, oldest first.
    pub fn tasks(&self) -> &[ScheduleTaskView] {
        &self.tasks
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The task under the cursor.
    pub fn selected(&self) -> Option<&ScheduleTaskView> {
        self.tasks.get(self.cursor)
    }

    /// The last run of a task this window has heard of.
    pub fn last_run(&self, task_id: i64) -> Option<&ScheduleRun> {
        self.latest.get(&task_id)
    }

    /// The history of the task under the cursor.
    pub fn history(&self) -> Option<&History> {
        self.history
            .as_ref()
            .filter(|h| Some(h.task_id) == self.selected().map(|t| t.task.id))
    }

    /// What shows.
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// The card that creates or changes a task.
    pub fn form(&self) -> Option<&TaskForm> {
        self.form.as_ref()
    }

    /// The preview of Claude Desktop's tasks.
    pub fn import(&self) -> Option<&ImportPick> {
        self.import.as_ref()
    }

    /// Whether a delete waits for its second press.
    pub fn delete_armed(&self, now: Instant) -> bool {
        self.armed_delete.is_some_and(|(id, at)| {
            Some(id) == self.selected().map(|t| t.task.id)
                && now.saturating_duration_since(at) < ARM_TIMEOUT
        })
    }

    /// What went wrong last.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// What went right last.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// Whether a call about `task_id` waits for its answer.
    pub fn busy(&self, task_id: i64) -> bool {
        self.asked.iter().any(|(_, asked)| {
            matches!(asked, Asked::Delete(id) | Asked::Enable(id) | Asked::RunNow(id) if *id == task_id)
        })
    }

    // --- Showing -------------------------------------------------------------------

    /// Shows the panel; the list and the last runs are read anew.
    pub fn open(&mut self) -> Vec<PanelRequest> {
        self.open = true;
        self.screen = Screen::List;
        self.reload()
    }

    /// Hides the panel. A card being filled in stays for the next opening.
    pub fn close(&mut self) {
        self.open = false;
        self.armed_delete = None;
        self.notice = None;
    }

    /// The link is up again: what shows is read anew.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        self.asked.clear();
        if let Some(form) = &mut self.form {
            form.saving = false;
        }
        if let Some(import) = &mut self.import {
            import.importing = false;
        }
        if self.open {
            let mut asks = self.reload();
            if self.screen == Screen::Form {
                asks.extend(self.form_sources());
            }
            asks
        } else {
            self.read = false;
            Vec::new()
        }
    }

    fn reload(&mut self) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        asks.extend(self.ask_once(PanelOp::ScheduleList, Asked::List));
        asks.extend(self.ask_latest());
        asks.extend(self.follow_cursor(true));
        asks
    }

    /// The newest runs of all tasks, for an engine older than 1.28 whose
    /// task views carry no last run.
    fn ask_latest(&mut self) -> Option<PanelRequest> {
        if self.engine_events {
            return None;
        }
        self.ask_once(
            PanelOp::ScheduleRuns(ScheduleRunsQuery {
                task_id: None,
                before: None,
                limit: Some(MAX_SCHEDULE_RUNS_LIMIT),
            }),
            Asked::Latest,
        )
    }

    /// Asks for the history of the task under the cursor when it is not
    /// the one held (or always, with `fresh`).
    fn follow_cursor(&mut self, fresh: bool) -> Option<PanelRequest> {
        let id = self.selected()?.task.id;
        let held = self.history.as_ref().is_some_and(|h| h.task_id == id);
        if held && !fresh {
            return None;
        }
        if !held {
            self.history = Some(History {
                task_id: id,
                runs: Vec::new(),
                read: false,
                next_before: None,
                cursor: 0,
            });
        }
        self.ask_once(PanelOp::ScheduleGet(id), Asked::Get(id))
    }

    // --- Moving --------------------------------------------------------------------

    /// One row down or up.
    pub fn step_cursor(&mut self, down: bool) -> Vec<PanelRequest> {
        if self.tasks.is_empty() {
            return Vec::new();
        }
        let last = self.tasks.len() - 1;
        let to = if down {
            (self.cursor + 1).min(last)
        } else {
            self.cursor.saturating_sub(1)
        };
        self.select(to)
    }

    /// Puts the cursor on `row`.
    pub fn select(&mut self, row: usize) -> Vec<PanelRequest> {
        if row >= self.tasks.len() {
            return Vec::new();
        }
        if row != self.cursor {
            self.armed_delete = None;
        }
        self.cursor = row;
        self.follow_cursor(false).into_iter().collect()
    }

    /// One run down or up in the history.
    pub fn step_run(&mut self, down: bool) {
        let Some(history) = self.history.as_mut() else {
            return;
        };
        if history.runs.is_empty() {
            return;
        }
        let last = history.runs.len() - 1;
        history.cursor = if down {
            (history.cursor + 1).min(last)
        } else {
            history.cursor.saturating_sub(1)
        };
    }

    /// Puts the history's cursor on `row`.
    pub fn select_run(&mut self, row: usize) {
        if let Some(history) = self.history.as_mut()
            && row < history.runs.len()
        {
            history.cursor = row;
        }
    }

    /// The next page of the history.
    pub fn more_runs(&mut self) -> Option<PanelRequest> {
        let history = self.history()?;
        let (id, before) = (history.task_id, history.next_before?);
        self.ask_once(
            PanelOp::ScheduleRuns(ScheduleRunsQuery {
                task_id: Some(id),
                before: Some(before),
                limit: Some(RUNS_PAGE),
            }),
            Asked::Runs(id),
        )
    }

    /// The session of the run under the history's cursor.
    pub fn run_session(&self) -> Option<SessionId> {
        let history = self.history()?;
        history.runs.get(history.cursor)?.session_id.clone()
    }

    // --- Acting on a task ----------------------------------------------------------

    /// Switches the task under the cursor on or off.
    pub fn toggle_enabled(&mut self) -> Option<PanelRequest> {
        let task = &self.selected()?.task;
        let (id, enabled) = (task.id, !task.enabled);
        if self.busy(id) {
            return None;
        }
        self.armed_delete = None;
        self.problem = None;
        self.notice = None;
        Some(self.ask(
            PanelOp::ScheduleSetEnabled(SetScheduleEnabled { id, enabled }),
            Asked::Enable(id),
        ))
    }

    /// Starts the task under the cursor now; also a switched-off one.
    pub fn run_now(&mut self) -> Option<PanelRequest> {
        let view = self.selected()?;
        let id = view.task.id;
        if view.running || self.busy(id) {
            return None;
        }
        self.armed_delete = None;
        self.problem = None;
        self.notice = None;
        Some(self.ask(PanelOp::ScheduleRunNow(id), Asked::RunNow(id)))
    }

    /// «Delete»: the first press arms, a second fresh press of the same task
    /// within [`ARM_TIMEOUT`] deletes. A held key is no press.
    pub fn press_delete(&mut self, held: bool, now: Instant) -> Option<PanelRequest> {
        if held {
            return None;
        }
        let id = self.selected()?.task.id;
        if self.busy(id) {
            return None;
        }
        if self.delete_armed(now) {
            self.armed_delete = None;
            self.notice = None;
            return Some(self.ask(PanelOp::ScheduleDelete(id), Asked::Delete(id)));
        }
        self.armed_delete = Some((id, now));
        self.notice = None;
        None
    }

    /// Focus left the panel: an armed delete is dropped.
    pub fn focus_left(&mut self) {
        self.armed_delete = None;
    }

    // --- The card ------------------------------------------------------------------

    /// An empty card for a new task in `time_zone`, in `cwd` when known.
    pub fn begin_new(&mut self, time_zone: &str, cwd: Option<String>) {
        self.form = Some(TaskForm::new(time_zone, cwd));
        self.pick_default = true;
        self.screen = Screen::Form;
        self.armed_delete = None;
        self.problem = None;
        self.notice = None;
    }

    /// The card of the task under the cursor.
    pub fn begin_edit(&mut self) -> Option<&TaskForm> {
        let form = TaskForm::from_task(&self.selected()?.task);
        self.form = Some(form);
        self.pick_default = false;
        self.screen = Screen::Form;
        self.armed_delete = None;
        self.problem = None;
        self.notice = None;
        self.form.as_ref()
    }

    /// Sets a field of the card.
    pub fn set_field(&mut self, field: Field, value: &str) {
        if field == Field::Model && !value.is_empty() {
            self.pick_default = false;
        }
        if let Some(form) = &mut self.form {
            form.set(field, value);
        }
    }

    fn form_sources(&mut self) -> Vec<PanelRequest> {
        self.providers = None;
        self.agents.clear();
        self.legacy = false;
        self.models = None;
        let mut asks = Vec::new();
        asks.extend(self.ask_once(PanelOp::ProvidersList, Asked::Providers));
        asks.extend(self.ask_once(PanelOp::Agents, Asked::Agents));
        asks
    }

    fn can_save_executor(&self) -> bool {
        let Some(form) = &self.form else {
            return false;
        };
        if self.tasks.iter().any(|t| {
            Some(t.task.id) == form.id
                && t.task.provider == form.provider
                && t.task.agent == form.agent
        }) {
            return true;
        }
        self.executors().iter().any(|(agent, provider, _, status)| {
            *agent == form.agent
                && *provider == form.provider
                && *status == ProviderStatus::Connected
        })
    }

    fn executors(&self) -> Vec<(AgentKind, Option<ProviderId>, String, ProviderStatus)> {
        let mut rows = Vec::new();
        if let Some(list) = &self.providers {
            for p in &list.providers {
                rows.push((
                    p.runtime,
                    p.id.is_custom().then(|| p.id.clone()),
                    p.name.clone(),
                    p.state.status,
                ));
            }
        }
        for a in &self.agents {
            if !a.agent.is_builtin() || self.legacy {
                let status = if a.cli_found == Some(false) || a.unguarded == Some(false) {
                    ProviderStatus::Unavailable
                } else {
                    ProviderStatus::Connected
                };
                rows.push((
                    a.agent,
                    None,
                    a.name
                        .clone()
                        .unwrap_or_else(|| a.agent.as_str().to_owned()),
                    status,
                ));
            }
        }
        if let Some(form) = &self.form
            && !rows
                .iter()
                .any(|(agent, id, _, _)| *agent == form.agent && *id == form.provider)
        {
            rows.push((
                form.agent,
                form.provider.clone(),
                form.provider
                    .as_ref()
                    .map_or(form.agent.as_str(), ProviderId::as_str)
                    .to_owned(),
                ProviderStatus::Unavailable,
            ));
        }
        rows
    }

    fn pick_executor(
        &mut self,
        agent: AgentKind,
        provider: Option<ProviderId>,
    ) -> Option<PanelRequest> {
        if !self.executors().iter().any(|(a, p, _, status)| {
            *a == agent && *p == provider && *status == ProviderStatus::Connected
        }) {
            return None;
        }
        let form = self.form.as_mut()?;
        if form.agent != agent || form.provider != provider {
            form.agent = agent;
            form.provider = provider;
            form.model.clear();
        }
        self.pick_default = false;
        self.request_models()
    }

    fn request_models(&mut self) -> Option<PanelRequest> {
        let form = self.form.as_ref()?;
        let agent = form.agent;
        if !agent.is_builtin()
            || form.provider.is_some()
            || self.models.as_ref().is_some_and(|m| m.agent == agent)
        {
            return None;
        }
        self.ask_once(PanelOp::Models(agent), Asked::Models(agent))
    }

    fn catalog_changed(&mut self) -> Vec<PanelRequest> {
        if self.asking(&Asked::Providers)
            || self.asking(&Asked::Agents)
            || self.screen != Screen::Form
        {
            return Vec::new();
        }
        let choices = self.executors();
        if self.pick_default {
            let mut ready = choices
                .iter()
                .filter(|(_, _, _, s)| *s == ProviderStatus::Connected);
            let default = self.providers.as_ref().map(|p| &p.default);
            let first = ready
                .clone()
                .find(|(agent, id, _, _)| {
                    default.is_some_and(|d| {
                        id.as_ref()
                            .map_or_else(|| d.builtin_agent() == Some(*agent), |p| p == d)
                    })
                })
                .or_else(|| ready.next());
            if let Some((agent, id, _, _)) = first {
                return self.pick_executor(*agent, id.clone()).into_iter().collect();
            }
        }
        if let Some(form) = &self.form
            && choices.iter().any(|(a, p, _, s)| {
                *a == form.agent && *p == form.provider && *s == ProviderStatus::Connected
            })
        {
            return self.request_models().into_iter().collect();
        }
        Vec::new()
    }

    /// Whether the card's task starts on its own once saved.
    pub fn set_enabled(&mut self, enabled: bool) {
        if let Some(form) = &mut self.form {
            form.enabled = enabled;
        }
    }

    /// «Save»: a card with problems shows them all and sends nothing.
    pub fn save(&mut self) -> Result<PanelRequest, Vec<(Field, FieldProblem)>> {
        if !self.can_save_executor() {
            return Err(Vec::new());
        }
        let Some(form) = self.form.as_mut() else {
            return Err(Vec::new());
        };
        if form.saving {
            return Err(Vec::new());
        }
        form.tried = true;
        let draft = form.draft()?;
        form.saving = true;
        self.problem = None;
        Ok(self.ask(PanelOp::ScheduleSave(Box::new(draft)), Asked::Save))
    }

    /// Leaves the card without saving.
    pub fn cancel_form(&mut self) {
        self.form = None;
        self.screen = Screen::List;
        self.problem = None;
    }

    // --- Claude Desktop ------------------------------------------------------------

    /// Shows the preview of Claude Desktop's tasks; nothing moves yet.
    pub fn open_import(&mut self) -> Vec<PanelRequest> {
        self.screen = Screen::Import;
        self.armed_delete = None;
        self.problem = None;
        self.notice = None;
        self.import = Some(ImportPick {
            preview: None,
            picked: BTreeSet::new(),
            cursor: 0,
            importing: false,
            result: None,
        });
        self.ask_once(PanelOp::ScheduleImportPreview, Asked::Preview)
            .into_iter()
            .collect()
    }

    /// One candidate down or up.
    pub fn step_import(&mut self, down: bool) {
        let Some(import) = self.import.as_mut() else {
            return;
        };
        let count = import.preview.as_ref().map_or(0, |p| p.candidates.len());
        if count == 0 {
            return;
        }
        import.cursor = if down {
            (import.cursor + 1).min(count - 1)
        } else {
            import.cursor.saturating_sub(1)
        };
    }

    /// Picks or unpicks the candidate in `row`; one moved before cannot be
    /// picked.
    pub fn toggle_import(&mut self, row: usize) {
        let Some(import) = self.import.as_mut() else {
            return;
        };
        let Some(candidate) = import.preview.as_ref().and_then(|p| p.candidates.get(row)) else {
            return;
        };
        import.cursor = row;
        if candidate.already_imported {
            return;
        }
        let folder = candidate.folder.clone();
        if !import.picked.remove(&folder) {
            import.picked.insert(folder);
        }
    }

    /// Picks the candidate under the cursor, or unpicks it.
    pub fn toggle_import_at_cursor(&mut self) {
        if let Some(row) = self.import.as_ref().map(|i| i.cursor) {
            self.toggle_import(row);
        }
    }

    /// Picks every candidate not moved before, or none when all are picked.
    pub fn toggle_import_all(&mut self) {
        let Some(import) = self.import.as_mut() else {
            return;
        };
        let Some(preview) = &import.preview else {
            return;
        };
        let movable: BTreeSet<String> = preview
            .candidates
            .iter()
            .filter(|c| !c.already_imported)
            .map(|c| c.folder.clone())
            .collect();
        import.picked = if import.picked == movable {
            BTreeSet::new()
        } else {
            movable
        };
    }

    /// Moves the picked tasks in. Nothing picked, nothing goes: an empty
    /// list would move every task.
    pub fn confirm_import(&mut self) -> Option<PanelRequest> {
        let import = self.import.as_mut()?;
        if import.importing || import.picked.is_empty() {
            return None;
        }
        import.importing = true;
        let folders = import.picked.iter().cloned().collect();
        self.problem = None;
        Some(self.ask(
            PanelOp::ScheduleImport(ImportSchedule { folders }),
            Asked::Import,
        ))
    }

    /// Back to the list from the preview.
    pub fn close_import(&mut self) {
        self.import = None;
        self.screen = Screen::List;
    }

    // --- Answers -------------------------------------------------------------------

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(r, _)| *r == request) else {
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        match asked {
            Asked::Providers => {
                self.legacy = matches!(
                    &outcome,
                    Ok(PanelReply::ProvidersRefused(
                        crate::providers::ProviderRefusal::Unsupported
                    ))
                );
                self.providers = if let Ok(PanelReply::Providers(list)) = outcome {
                    Some(list)
                } else {
                    None
                };
                return self.catalog_changed();
            }
            Asked::Agents => {
                self.agents = if let Ok(PanelReply::Agents(agents)) = outcome {
                    agents
                } else {
                    Vec::new()
                };
                return self.catalog_changed();
            }
            Asked::Models(agent) => {
                if self
                    .form
                    .as_ref()
                    .is_some_and(|f| f.agent == agent && f.provider.is_none())
                    && let Ok(PanelReply::Models(list)) = outcome
                {
                    self.models = Some(list);
                }
                return Vec::new();
            }
            _ => {}
        }
        match outcome {
            Ok(PanelReply::ScheduleRefused(refusal)) => self.refused(asked, refusal),
            Err(error) => {
                self.failed(&asked);
                self.problem = Some(Problem::Failed(error));
                Vec::new()
            }
            Ok(reply) => self.answered(asked, reply),
        }
    }

    fn failed(&mut self, asked: &Asked) {
        match asked {
            Asked::Save => {
                if let Some(form) = &mut self.form {
                    form.saving = false;
                }
            }
            Asked::Import => {
                if let Some(import) = &mut self.import {
                    import.importing = false;
                }
            }
            _ => {}
        }
    }

    fn refused(&mut self, asked: Asked, refusal: ScheduleRefusal) -> Vec<PanelRequest> {
        self.failed(&asked);
        if refusal == ScheduleRefusal::Unsupported {
            self.unsupported = true;
            self.read = true;
            self.problem = None;
            return Vec::new();
        }
        let mut asks = Vec::new();
        if refusal == ScheduleRefusal::Gone {
            match asked {
                Asked::Get(id)
                | Asked::Runs(id)
                | Asked::Delete(id)
                | Asked::Enable(id)
                | Asked::RunNow(id) => self.remove(id),
                _ => {}
            }
            asks.extend(self.ask_once(PanelOp::ScheduleList, Asked::List));
        }
        self.problem = Some(Problem::Refused(refusal));
        asks
    }

    fn answered(&mut self, asked: Asked, reply: PanelReply) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        match (asked, reply) {
            (Asked::List, PanelReply::ScheduleList(list)) => {
                let keep = self.selected().map(|t| t.task.id);
                self.tasks = list.tasks;
                let last: Vec<ScheduleRun> = self
                    .tasks
                    .iter()
                    .filter_map(|t| t.last_run.clone())
                    .collect();
                for run in last {
                    self.note_latest(run);
                }
                self.scheduler_enabled = list.scheduler_enabled;
                self.read = true;
                self.unsupported = false;
                self.cursor = keep
                    .and_then(|id| self.tasks.iter().position(|t| t.task.id == id))
                    .unwrap_or(self.cursor)
                    .min(self.tasks.len().saturating_sub(1));
                asks.extend(self.follow_cursor(false));
            }
            (Asked::Latest, PanelReply::ScheduleRuns(page)) => {
                for run in page.runs {
                    self.note_latest(run);
                }
            }
            (Asked::Get(id), PanelReply::ScheduleDetail(detail)) => {
                self.upsert(detail.task);
                let next_before = (detail.runs.len() >= navak_ipc::SCHEDULE_GET_RUNS as usize)
                    .then(|| detail.runs.last().map(|r| r.id))
                    .flatten();
                for run in &detail.runs {
                    self.note_latest(run.clone());
                }
                if let Some(history) = self.history.as_mut().filter(|h| h.task_id == id) {
                    // Runs heard of by event while the page was read stay.
                    let mut runs = detail.runs;
                    for run in history.runs.drain(..) {
                        if !runs.iter().any(|r| r.id == run.id) {
                            runs.push(run);
                        }
                    }
                    runs.sort_by_key(|r| std::cmp::Reverse(r.id));
                    history.runs = runs;
                    history.read = true;
                    history.next_before = next_before;
                    history.cursor = history.cursor.min(history.runs.len().saturating_sub(1));
                }
            }
            (Asked::Runs(id), PanelReply::ScheduleRuns(page)) => {
                if let Some(history) = self.history.as_mut().filter(|h| h.task_id == id) {
                    for run in page.runs {
                        if !history.runs.iter().any(|r| r.id == run.id) {
                            history.runs.push(run);
                        }
                    }
                    history.next_before = page.next_before;
                }
            }
            (Asked::Save, PanelReply::ScheduleTask(view)) => {
                let id = view.task.id;
                self.upsert(*view);
                self.form = None;
                self.screen = Screen::List;
                self.notice = Some(Notice::Saved);
                if let Some(row) = self.tasks.iter().position(|t| t.task.id == id) {
                    asks.extend(self.select(row));
                }
            }
            (Asked::Enable(_), PanelReply::ScheduleTask(view)) => self.upsert(*view),
            (Asked::Delete(id), PanelReply::ScheduleDeleted) => {
                self.remove(id);
                self.notice = Some(Notice::Deleted);
                asks.extend(self.follow_cursor(false));
            }
            (Asked::RunNow(_), PanelReply::ScheduleRunStarted(run)) => {
                self.notice = Some(Notice::Started);
                self.on_run(*run);
            }
            (Asked::Preview, PanelReply::ScheduleImportPreview(preview)) => {
                if let Some(import) = self.import.as_mut() {
                    // Every task that came in complete is picked; one that
                    // needs setting up by hand is left to the owner.
                    import.picked = preview
                        .candidates
                        .iter()
                        .filter(|c| !c.already_imported && !c.needs_manual_setup)
                        .map(|c| c.folder.clone())
                        .collect();
                    import.preview = Some(*preview);
                }
            }
            (Asked::Import, PanelReply::ScheduleImported(imported)) => {
                for view in &imported.created {
                    self.upsert(view.clone());
                }
                self.notice = Some(Notice::Imported {
                    created: imported.created.len(),
                    already: imported.already_imported.len(),
                    refused: imported.refused.len() + imported.not_found.len(),
                });
                if let Some(import) = self.import.as_mut() {
                    import.importing = false;
                    import.picked.clear();
                    import.result = Some(*imported);
                }
                // The preview's marks of what moved before are read anew.
                asks.extend(self.ask_once(PanelOp::ScheduleImportPreview, Asked::Preview));
                asks.extend(self.follow_cursor(false));
            }
            _ => {}
        }
        asks
    }

    // --- Events --------------------------------------------------------------------

    /// `schedule.changed` or `schedule.run`.
    pub fn on_event(&mut self, event: &Event) -> Vec<PanelRequest> {
        match event {
            Event::ProvidersChanged { .. } | Event::ProvidersRemoved { .. }
                if self.open && self.screen == Screen::Form =>
            {
                self.ask_once(PanelOp::ProvidersList, Asked::Providers)
                    .into_iter()
                    .collect()
            }
            Event::ScheduleChanged { task_id, task } => {
                match task {
                    Some(view) => self.upsert((**view).clone()),
                    None => self.remove(*task_id),
                }
                self.follow_cursor(false).into_iter().collect()
            }
            Event::ScheduleRun { run, next_run_at } if self.engine_events => {
                // The event names the task's next start as it is now.
                if let Some(view) = self.tasks.iter_mut().find(|t| t.task.id == run.task_id) {
                    view.next_run_at = *next_run_at;
                }
                self.on_run((**run).clone());
                Vec::new()
            }
            Event::ScheduleRun { run, .. } => {
                let stale = self.tasks.iter().any(|t| {
                    t.task.id == run.task_id && t.next_run_at.is_some_and(|next| next <= run.slot)
                });
                self.on_run((**run).clone());
                // The task's next start passed with this run: the list
                // holds the new one.
                if stale && self.open {
                    self.ask_once(PanelOp::ScheduleList, Asked::List)
                        .into_iter()
                        .collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn on_run(&mut self, run: ScheduleRun) {
        let running = run.status == RunStatus::Running;
        if let Some(view) = self.tasks.iter_mut().find(|t| t.task.id == run.task_id) {
            if running {
                view.running = true;
            } else if self
                .latest
                .get(&run.task_id)
                .is_none_or(|last| last.id == run.id || last.status != RunStatus::Running)
            {
                view.running = false;
            }
        }
        if let Some(history) = self.history.as_mut().filter(|h| h.task_id == run.task_id) {
            match history.runs.iter_mut().find(|r| r.id == run.id) {
                Some(held) => *held = run.clone(),
                None => {
                    let at = history
                        .runs
                        .iter()
                        .position(|r| r.id < run.id)
                        .unwrap_or(history.runs.len());
                    history.runs.insert(at, run.clone());
                    // The cursor stays on the run it was on.
                    if at <= history.cursor && history.runs.len() > 1 {
                        history.cursor += 1;
                    }
                }
            }
        }
        self.note_latest(run);
    }

    /// Keeps the newest run of a task: the latest start time, then the
    /// latest record.
    fn note_latest(&mut self, run: ScheduleRun) {
        let newer = self
            .latest
            .get(&run.task_id)
            .is_none_or(|held| (run.slot, run.id) >= (held.slot, held.id));
        if newer {
            self.latest.insert(run.task_id, run);
        }
    }

    fn upsert(&mut self, view: ScheduleTaskView) {
        if let Some(run) = view.last_run.clone() {
            self.note_latest(run);
        }
        match self.tasks.iter_mut().find(|t| t.task.id == view.task.id) {
            Some(held) => *held = view,
            None => {
                let at = self
                    .tasks
                    .iter()
                    .position(|t| t.task.id > view.task.id)
                    .unwrap_or(self.tasks.len());
                let selected = self.selected().map(|t| t.task.id);
                self.tasks.insert(at, view);
                if let Some(id) = selected {
                    self.cursor = self
                        .tasks
                        .iter()
                        .position(|t| t.task.id == id)
                        .unwrap_or(self.cursor);
                }
            }
        }
    }

    fn remove(&mut self, task_id: i64) {
        let Some(at) = self.tasks.iter().position(|t| t.task.id == task_id) else {
            return;
        };
        self.tasks.remove(at);
        self.latest.remove(&task_id);
        if at < self.cursor || self.cursor >= self.tasks.len() {
            self.cursor = self.cursor.saturating_sub(1);
        }
        if self.history.as_ref().is_some_and(|h| h.task_id == task_id) {
            self.history = None;
        }
        if self.armed_delete.is_some_and(|(id, _)| id == task_id) {
            self.armed_delete = None;
        }
    }
}
