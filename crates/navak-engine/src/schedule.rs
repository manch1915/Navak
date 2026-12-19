//! Scheduled tasks in the engine: the tick that starts them, the follower that sees
//! their runs end, and the `schedule.*` methods.
//!
//! Every tick reads the tasks and asks [`navak_schedule::Planner`] what is due. A start
//! is claimed in the database (its run row, unique per task and start time) before the
//! session is created, so no restart can start the same start time twice: a claim the
//! previous engine made and never followed up ends as interrupted when the engine
//! starts. A run is an ordinary agent session with the task's prompt as its first
//! message; it ends when that session's turn ends. The outbox guards it like any other
//! session, so a task has no way out of its own.
//!
//! Time comes from a [`Clock`], so every rule is tested on a made-up clock. The wall
//! clock decides what is due; the monotonic one measures run budgets and, compared with
//! the wall clock between ticks, tells a clock change or a wake from sleep.
//!
//! Logs carry ids, counts and times only: never a prompt, a task name or a folder.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{
    DeliveryMode, NewSession, QueueItemId, QueueStatus, SessionClass, SessionId, SessionState,
    Timestamp,
};
use navak_core::schedule::{
    DEFAULT_CATCH_UP_DAYS, ImportKey, RunReason, RunStatus, ScheduleRun, ScheduledTask, TaskDraft,
};
use navak_ipc::{
    ErrorCode, Event, ImportCandidateView, ImportSchedule, ImportScheduleSource, ImportSkippedView,
    RpcError, ScheduleImportPreview, ScheduleImported, ScheduleRunPage, ScheduleRunsQuery,
    ScheduleTaskDetail, ScheduleTaskList, ScheduleTaskView, ScheduleWhen,
};
use navak_schedule::import::{self, ImportAction, ImportSources, Note, ScheduleSource};
use navak_schedule::{
    BudgetVerdict, Decision, Lang, OverlapPolicy, PlanConfig, Planner, RunBudget, RunCounters,
    Schedule, SchedulerState, SignedDuration, SkipReason, StartKind, Task, TaskId, TaskState,
};
use navak_sessions::{ManagerEvent, SessionManager};
use navak_store::{RunFilter, SkippedSlots, Store};
use tokio::sync::broadcast;

use crate::handler::{sessions_error, store_error};

#[cfg(test)]
mod tests;

/// How often the tick runs. Claude Desktop checks once a minute; half of that keeps a
/// start within a minute of its time and a run's time budget within half a minute.
pub(crate) const TICK: Duration = Duration::from_secs(30);

/// A difference between the wall clock and the monotonic clock over one tick larger
/// than this means the clock was changed or the computer slept.
const JUMP_THRESHOLD: Duration = Duration::from_secs(60);

/// How long an interrupted run's turn gets to stop before its process is killed.
const STOP_GRACE: Duration = Duration::from_secs(15);

/// The time sources of the scheduler.
pub(crate) trait Clock: Send + Sync + 'static {
    /// The wall clock: decides what is due.
    fn wall(&self) -> navak_schedule::Timestamp;
    /// A monotonic clock from an arbitrary origin: measures budgets.
    fn monotonic(&self) -> Duration;
}

/// The computer's clocks.
#[derive(Debug)]
pub(crate) struct SystemClock {
    origin: std::time::Instant,
}

impl SystemClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn wall(&self) -> navak_schedule::Timestamp {
        navak_schedule::Timestamp::now()
    }

    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Starts and stops the sessions of runs.
pub(crate) trait Launcher: Send + Sync + 'static {
    /// Creates the run's session; the prompt is sent separately, so the session is
    /// known before its turn can end.
    fn create(
        &self,
        task: &ScheduledTask,
    ) -> impl Future<Output = Result<SessionId, RpcError>> + Send;
    /// Whether the task's provider can take its run now. A run whose provider cannot is
    /// skipped with [`RunReason::ProviderUnavailable`]; it never goes to another
    /// provider.
    fn provider_ready(&self, task: &ScheduledTask) -> impl Future<Output = bool> + Send {
        let _ = task;
        std::future::ready(true)
    }
    /// Sends the task's prompt as the session's first message; returns that message.
    fn send(
        &self,
        session: &SessionId,
        prompt: &str,
        run_id: i64,
    ) -> impl Future<Output = Result<QueueItemId, RpcError>> + Send;
    /// Where the run's message stands in its session now, as the store has it; `None`
    /// when that could not be read.
    fn message_state(
        &self,
        session: &SessionId,
        message: QueueItemId,
    ) -> impl Future<Output = Option<MessageState>> + Send;
    /// Stops the run whose prompt is `message`: withdraws the prompt while it still
    /// waits, and interrupts its turn while it is answered, killing the session's process
    /// when that turn does not stop. A turn of another message is never stopped.
    fn stop(&self, session: &SessionId, message: QueueItemId) -> impl Future<Output = ()> + Send;
}

/// Where a run's message stands in its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageState {
    /// Waiting, or its turn is running: [`QueueStatus::Queued`] or
    /// [`QueueStatus::Sending`].
    Open(QueueStatus),
    /// Its turn is over, or it left the queue unsent.
    Closed(QueueStatus),
    /// The session failed before the message was answered.
    SessionFailed,
    /// The session or the message is gone.
    Gone,
}

/// The engine's sessions as a [`Launcher`].
#[derive(Debug, Clone)]
pub(crate) struct ManagerLauncher {
    pub(crate) manager: SessionManager,
    /// Where the runs' messages are read.
    pub(crate) store: Store,
    /// Whether a task's custom provider is connected.
    pub(crate) providers: crate::providers::Providers,
    pub(crate) acp_agents: Arc<crate::acp_agents::AcpAgents>,
    pub(crate) default_model: Option<String>,
    pub(crate) mcp_profile: String,
}

impl Launcher for ManagerLauncher {
    async fn provider_ready(&self, task: &ScheduledTask) -> bool {
        match &task.provider {
            None => match task.agent {
                navak_core::model::AgentKind::Other(id) => {
                    self.acp_agents.launch(id.as_str()).is_some()
                }
                agent => {
                    self.providers.builtin_state(agent).status
                        == navak_core::provider::ProviderStatus::Connected
                }
            },
            Some(provider) => self.providers.ready(provider, task.agent).await,
        }
    }

    async fn create(&self, task: &ScheduledTask) -> Result<SessionId, RpcError> {
        let Some(cwd) = task.cwd.clone() else {
            return Err(RpcError::bad_request("the task has no folder"));
        };
        if !Path::new(&cwd).is_dir() {
            return Err(RpcError::bad_request("the task's folder does not exist"));
        }
        // The task's custom provider goes with its session, which then starts only on
        // it; the configured default model is the user's own sign-in's.
        let custom = task.provider.is_some();
        let new = NewSession {
            provider: task.provider.clone(),
            agent: task.agent,
            cwd,
            title: Some(task.name.clone()),
            // Automation: limited apart from the user's own sessions, and shown with them.
            class: SessionClass::Background,
            model: task
                .model
                .clone()
                .or_else(|| (!custom).then(|| self.default_model.clone()).flatten()),
            effort: None,
            permission_mode: task.permission_mode.clone(),
            mcp_profile: Some(self.mcp_profile.clone()),
        };
        self.manager
            .create(new)
            .await
            .map(|session| session.id)
            .map_err(sessions_error)
    }

    async fn send(
        &self,
        session: &SessionId,
        prompt: &str,
        run_id: i64,
    ) -> Result<QueueItemId, RpcError> {
        // The run's id names the message: a repeated send finds the first.
        let client_id = format!("schedule-run-{run_id}");
        self.manager
            .send_once(
                session,
                prompt,
                DeliveryMode::AfterTurn,
                &[],
                Some(&client_id),
            )
            .await
            .map(|pushed| pushed.item.id)
            .map_err(sessions_error)
    }

    async fn message_state(
        &self,
        session: &SessionId,
        message: QueueItemId,
    ) -> Option<MessageState> {
        read_message_state(&self.store, session, message).await
    }

    async fn stop(&self, session: &SessionId, message: QueueItemId) {
        stop_turn(&self.manager, &self.store, session, message, STOP_GRACE).await;
    }
}

/// [`Launcher::message_state`] read from the store.
async fn read_message_state(
    store: &Store,
    session: &SessionId,
    message: QueueItemId,
) -> Option<MessageState> {
    let id = session.clone();
    let read = store
        .call(move |db| match db.session(&id) {
            Ok(session) => db
                .queue_item(message)
                .map(|item| Some((session.state, item.status))),
            Err(navak_store::Error::SessionNotFound(_)) => Ok(None),
            Err(err) => Err(err),
        })
        .await;
    match read {
        Ok(Some((state, status @ (QueueStatus::Queued | QueueStatus::Sending)))) => {
            Some(if state == SessionState::Failed {
                MessageState::SessionFailed
            } else {
                MessageState::Open(status)
            })
        }
        Ok(Some((_, status))) => Some(MessageState::Closed(status)),
        Ok(None) | Err(navak_store::Error::QueueItemNotFound(_)) => Some(MessageState::Gone),
        Err(err) => {
            tracing::debug!(session = %session, %err, "schedule: a run's message could not be read");
            None
        }
    }
}

/// Stops the run whose prompt is `message`. A prompt that still waits is withdrawn, so
/// it never reaches the agent (the queue may be held, by a limit pause, and let it go
/// later). A prompt being answered has its turn interrupted, and the session's process is
/// killed when it is still answered after `grace`. A turn that answers another message,
/// one a person wrote into the session, is neither interrupted nor its queue held.
async fn stop_turn(
    manager: &SessionManager,
    store: &Store,
    session: &SessionId,
    message: QueueItemId,
    grace: Duration,
) {
    let mut state = read_message_state(store, session, message).await;
    if state == Some(MessageState::Open(QueueStatus::Queued)) {
        match manager.cancel_queued(message).await {
            Ok(_) => return,
            Err(err) => {
                // Taken into a turn since it was read: that turn is the run's to stop.
                tracing::debug!(session = %session, %err, "schedule: withdrawing a run's prompt failed");
                state = read_message_state(store, session, message).await;
            }
        }
    }
    match state {
        Some(MessageState::Open(QueueStatus::Sending)) => {
            if let Err(err) = manager.interrupt_with(session, false).await {
                tracing::debug!(session = %session, %err, "schedule: interrupting a run's turn failed");
            }
        }
        // Not known now: the look after the grace decides.
        None => {}
        // Answered, gone, or its session failed: nothing of the run goes on.
        Some(_) => return,
    }
    let (manager, store, session) = (manager.clone(), store.clone(), session.clone());
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        // Only the run's own turn is killed. Once its message is answered, a turn that
        // runs now is another message's: one a person wrote into the session meanwhile.
        let going = read_message_state(&store, &session, message).await
            == Some(MessageState::Open(QueueStatus::Sending));
        if going {
            tracing::warn!(session = %session, "schedule: a stopped run's turn went on; killing its process");
            if let Err(err) = manager.kill(&session).await {
                tracing::warn!(session = %session, %err, "schedule: killing a run's process failed");
            }
        }
    });
}

/// Where `schedule.import` reads from.
#[derive(Debug, Clone, Default)]
pub(crate) struct ImportPaths {
    /// The Claude settings folder; `None` for `CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub(crate) claude_dir: Option<PathBuf>,
    /// Claude Desktop's data folders; `None` for its own folders.
    pub(crate) desktop_dirs: Option<Vec<PathBuf>>,
}

/// Settings of the scheduler.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScheduleSettings {
    /// Tasks start on their own.
    pub(crate) enabled: bool,
    /// Where imports read from.
    pub(crate) import: ImportPaths,
    /// The largest share of the agent's five-hour limit one run may use, in percent;
    /// `None`: no such budget.
    pub(crate) max_limit_percent: Option<u8>,
}

/// The share (0.0 to 1.0) of an agent's five-hour limit used now, as the engine last heard
/// it; `None` when unknown.
pub(crate) type LimitReader =
    Arc<dyn Fn(navak_core::model::AgentKind) -> Option<f64> + Send + Sync>;

/// Sends an event to the clients.
pub(crate) type Publish = Arc<dyn Fn(Event) + Send + Sync>;

/// A run going on now, as the engine follows it.
#[derive(Debug, Clone)]
struct Live {
    reason: RunReason,
    session: Option<SessionId>,
    /// The prompt as queued in the session, once it is.
    message: Option<QueueItemId>,
    /// The last check of the store found the message answered while no event had
    /// ended the run.
    seen_closed: bool,
    started: Duration,
    /// The subscription and its initial five-hour share, only for runs on that account.
    subscription: Option<(navak_core::model::AgentKind, f64)>,
    /// Tool results of the main conversation: each starts another model request.
    tool_results: u32,
    budget: RunBudget,
}

#[derive(Debug, Default)]
struct State {
    live: HashMap<i64, Live>,
    last_tick: Option<(navak_schedule::Timestamp, Duration)>,
    jumps: u32,
}

/// The scheduler: cheap to clone.
pub(crate) struct Scheduler<L> {
    inner: Arc<Inner<L>>,
}

impl<L> Clone for Scheduler<L> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<L> std::fmt::Debug for Scheduler<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduler")
            .field("enabled", &self.inner.settings.enabled)
            .finish_non_exhaustive()
    }
}

struct Inner<L> {
    store: Store,
    launcher: L,
    clock: Arc<dyn Clock>,
    publish: Publish,
    settings: ScheduleSettings,
    state: Mutex<State>,
    /// Woken when the computer resumes: one tick at once instead of at the next interval.
    wake: Arc<tokio::sync::Notify>,
    /// Reads the agents' limit share for the runs' share budget; unset: none is checked.
    limits: std::sync::OnceLock<LimitReader>,
}

/// The engine's scheduler.
pub(crate) type ScheduleOps = Scheduler<ManagerLauncher>;

impl<L: Launcher> Scheduler<L> {
    pub(crate) fn new(
        store: Store,
        launcher: L,
        clock: Arc<dyn Clock>,
        publish: Publish,
        settings: ScheduleSettings,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                launcher,
                clock,
                publish,
                settings,
                state: Mutex::new(State::default()),
                wake: Arc::new(tokio::sync::Notify::new()),
                limits: std::sync::OnceLock::new(),
            }),
        }
    }

    /// What a resume from sleep pokes: the next tick runs at once. A wake that comes while
    /// no tick waits is kept for the next wait, so it is never lost.
    pub(crate) fn wake_handle(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.inner.wake)
    }

    /// Sets where the limit share of a run's agent is read. Only the first call counts.
    pub(crate) fn set_limit_reader(&self, reader: LimitReader) {
        let _ = self.inner.limits.set(reader);
    }

    fn limit_share(&self, agent: navak_core::model::AgentKind) -> Option<f64> {
        self.inner.limits.get().and_then(|read| read(agent))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ms(&self) -> Timestamp {
        self.inner.clock.wall().as_millisecond()
    }

    /// Publishes a run with its task's next start time as it is now, so a list does not
    /// have to read every task again after each run.
    async fn publish_run(&self, run: ScheduleRun) {
        let task_id = run.task_id;
        let next_run_at = match self
            .inner
            .store
            .call(move |db| db.schedule_task(task_id))
            .await
        {
            Ok(task) => self.view(task, false).next_run_at,
            // A deleted task has no next start.
            Err(_) => None,
        };
        (self.inner.publish)(Event::ScheduleRun {
            run: Box::new(run),
            next_run_at,
        });
    }

    /// Ends the runs the previous engine left going: their sessions were put to sleep
    /// with it, and their start times are never started again. Call before the first
    /// tick.
    pub(crate) async fn recover(&self) {
        let at = self.now_ms();
        match self
            .inner
            .store
            .call(move |db| db.recover_schedule_runs(at))
            .await
        {
            Ok(ended) => {
                if !ended.is_empty() {
                    tracing::warn!(
                        runs = ended.len(),
                        "schedule: runs the previous engine left going ended as interrupted"
                    );
                }
                for run in ended {
                    self.publish_run(run).await;
                }
            }
            Err(err) => tracing::error!(%err, "schedule: could not end the previous engine's runs"),
        }
    }

    /// Ticks every [`TICK`] until the task is dropped.
    pub(crate) async fn run_forever(self, on_wake: impl Fn()) {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let resumed = tokio::select! {
                _ = interval.tick() => false,
                () = self.inner.wake.notified() => {
                    tracing::info!("schedule: the computer woke; one tick now for missed start times");
                    // The next regular tick counts from now.
                    interval.reset();
                    true
                }
            };
            self.tick_with_wake(resumed, &on_wake).await;
        }
    }

    /// Follows the sessions' events until the channel closes: turn ends end runs,
    /// tool results count turns.
    pub(crate) async fn follow(self, mut events: broadcast::Receiver<ManagerEvent>) {
        loop {
            match events.recv().await {
                Ok(event) => self.on_event(&event).await,
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(
                        missed,
                        "schedule: missed session events; reading the runs' ends from the store"
                    );
                    self.end_unheard(true).await;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// How many clock jumps or wakes the ticks have seen.
    #[cfg(test)]
    pub(crate) fn jumps(&self) -> u32 {
        self.state().jumps
    }

    /// One tick: run ends no event brought, budgets, then what is due.
    #[cfg(test)]
    pub(crate) async fn tick(&self) {
        self.tick_with_wake(false, &|| {}).await;
    }

    async fn tick_with_wake(&self, resumed: bool, on_wake: &impl Fn()) {
        let now = self.inner.clock.wall();
        let mono = self.inner.clock.monotonic();
        if self.note_jump(now, mono) || resumed {
            on_wake();
        }
        // Ends first: a run whose turn is over is not stopped for its budget, which could
        // only reach whatever its session answers now.
        self.end_unheard(false).await;
        self.check_budgets(mono).await;
        if let Err(err) = self.plan_and_start(now).await {
            tracing::error!(%err, "schedule: a tick failed");
        }
    }

    fn note_jump(&self, now: navak_schedule::Timestamp, mono: Duration) -> bool {
        let mut state = self.state();
        if let Some((wall0, mono0)) = state.last_tick.replace((now, mono)) {
            let wall_ms = now.as_millisecond() - wall0.as_millisecond();
            let mono_ms = i64::try_from(mono.saturating_sub(mono0).as_millis()).unwrap_or(i64::MAX);
            let drift = wall_ms.saturating_sub(mono_ms);
            if drift.unsigned_abs() > JUMP_THRESHOLD.as_millis() as u64 {
                state.jumps += 1;
                tracing::info!(
                    drift_secs = drift / 1000,
                    "schedule: the clock jumped or the computer woke; checking for missed start times"
                );
                return true;
            }
        }
        false
    }

    async fn plan_and_start(
        &self,
        now: navak_schedule::Timestamp,
    ) -> Result<(), navak_store::Error> {
        let (tasks, cursors, running) = self
            .inner
            .store
            .call(|db| {
                let running: HashSet<i64> = db
                    .running_schedule_runs()?
                    .into_iter()
                    .map(|run| run.task_id)
                    .collect();
                Ok((db.local_schedule_tasks()?, db.schedule_cursors()?, running))
            })
            .await?;
        let now_ms = now.as_millisecond();
        let cursors: HashMap<i64, Timestamp> = cursors.into_iter().collect();
        let mut handled = Vec::with_capacity(tasks.len());
        for task in tasks {
            let cursor = cursors.get(&task.id).copied().unwrap_or(now_ms);
            if self.inner.settings.enabled
                && let Err(err) = self
                    .plan_task(&task, cursor, running.contains(&task.id), now)
                    .await
            {
                if !matches!(
                    err,
                    navak_store::Error::ScheduleTaskChanged(_)
                        | navak_store::Error::ScheduleNotOwned(_)
                ) {
                    tracing::error!(task = task.id, %err, "schedule: a slot could not be recorded");
                }
                continue;
            }
            handled.push((task, cursor));
        }
        // Every task's start times up to now are handled, also with the scheduler off,
        // so switching it on does not catch up the time it was off.
        self.inner
            .store
            .call(move |db| db.advance_current_schedule_cursors(&handled, now_ms))
            .await
    }

    async fn plan_task(
        &self,
        task: &ScheduledTask,
        cursor: Timestamp,
        running: bool,
        now: navak_schedule::Timestamp,
    ) -> Result<(), navak_store::Error> {
        if !task.enabled || task.cwd.is_none() {
            return Ok(());
        }
        let Some(Ok(schedule)) = task
            .cron
            .as_deref()
            .map(|c| Schedule::parse(c, &task.time_zone))
        else {
            return Ok(());
        };
        let id = TaskId(u64::try_from(task.id).unwrap_or_default());
        // The stored cursor may be ahead of a clock set back: a start time that already
        // ran keeps its row, and its claim inserts nothing.
        let last_seen =
            navak_schedule::Timestamp::from_millisecond(cursor.min(now.as_millisecond()))
                .unwrap_or(now);
        let mut state = SchedulerState::new();
        state.insert(
            id,
            TaskState {
                last_seen,
                running,
                queued: None,
            },
        );
        let planner = Planner {
            config: plan_config(task.catch_up_days),
        };
        let planned = Task {
            id,
            schedule,
            overlap: OverlapPolicy::Skip,
            enabled: true,
        };
        for decision in planner.plan(&[planned], &state, now) {
            match decision {
                Decision::Skip {
                    skipped, reason, ..
                } => self.record_skip(task, cursor, skipped, reason, now).await?,
                Decision::Start { slot, kind, .. } => {
                    let reason = match kind {
                        StartKind::OnTime => RunReason::OnTime,
                        StartKind::CatchUp | StartKind::FromQueue => RunReason::CatchUp,
                    };
                    let slot_ms = slot.as_millisecond();
                    // A manual run may have started since the tick read which tasks run.
                    match self
                        .start(task.clone(), Some(cursor), slot_ms, reason)
                        .await
                    {
                        Err(StartError::Busy) => {
                            let one = navak_schedule::Skipped {
                                first: slot,
                                last: slot,
                                count: 1,
                                capped: false,
                            };
                            self.record_skip(task, cursor, one, SkipReason::PreviousRunActive, now)
                                .await?;
                        }
                        Err(StartError::Claim(err)) => return Err(err),
                        _ => {}
                    }
                }
                // Tasks skip on overlap; nothing is ever queued.
                Decision::Queue { .. } => {}
            }
        }
        Ok(())
    }

    async fn record_skip(
        &self,
        task: &ScheduledTask,
        cursor: Timestamp,
        skipped: navak_schedule::Skipped,
        reason: SkipReason,
        now: navak_schedule::Timestamp,
    ) -> Result<(), navak_store::Error> {
        let (status, reason) = match reason {
            SkipReason::Missed => (RunStatus::Skipped, RunReason::Missed),
            SkipReason::OutsideCatchUpWindow => {
                (RunStatus::Skipped, RunReason::OutsideCatchUpWindow)
            }
            SkipReason::Superseded => (RunStatus::Skipped, RunReason::Superseded),
            SkipReason::PreviousRunActive | SkipReason::AlreadyQueued => {
                (RunStatus::Overlapped, RunReason::PreviousRunActive)
            }
        };
        let skip = SkippedSlots {
            task_id: task.id,
            first: skipped.first.as_millisecond(),
            last: skipped.last.as_millisecond(),
            count: skipped.count,
            status,
            reason,
            at: now.as_millisecond(),
        };
        let expected = task.clone();
        if let Some(run) = self
            .inner
            .store
            .call(move |db| {
                db.record_current_schedule_slot(
                    &expected,
                    Some(cursor),
                    navak_store::ScheduleSlot::Skip(skip),
                )
            })
            .await?
        {
            tracing::info!(
                task = task.id,
                count = skipped.count,
                reason = reason.as_str(),
                "schedule: start times skipped"
            );
            self.publish_run(run).await;
        }
        Ok(())
    }

    /// Claims the start time and starts the run; refused while another run of the task
    /// goes, so a manual run and a tick cannot both start one.
    async fn start(
        &self,
        task: ScheduledTask,
        cursor: Option<Timestamp>,
        slot: Timestamp,
        reason: RunReason,
    ) -> Result<ScheduleRun, StartError> {
        let at = self.now_ms();
        let task_id = task.id;
        let expected = task.clone();
        let claimed = self
            .inner
            .store
            .call(move |db| {
                db.record_current_schedule_slot(
                    &expected,
                    cursor,
                    navak_store::ScheduleSlot::Start { slot, reason, at },
                )
            })
            .await
            .map_err(|err| match err {
                navak_store::Error::ScheduleTaskBusy(_) => StartError::Busy,
                other => StartError::Claim(other),
            })?;
        let Some(run) = claimed else {
            // The start time has a row already: it ran, or was claimed before a restart.
            return Err(StartError::Handled);
        };
        let mono = self.inner.clock.monotonic();
        let subscription = if task.provider.is_none() {
            self.limit_share(task.agent)
                .map(|share| (task.agent, share))
        } else {
            None
        };
        self.state().live.insert(
            run.id,
            Live {
                reason,
                session: None,
                message: None,
                seen_closed: false,
                started: mono,
                subscription,
                tool_results: 0,
                budget: RunBudget {
                    max_duration: task
                        .max_run_secs
                        .map(|s| SignedDuration::from_secs(i64::from(s))),
                    max_turns: task.max_turns,
                    max_limit_share: self.inner.settings.max_limit_percent.map(f64::from),
                },
            },
        );
        tracing::info!(
            task = task_id,
            run = run.id,
            reason = reason.as_str(),
            "schedule: run starting"
        );
        self.publish_run(run.clone()).await;
        if !self.inner.launcher.provider_ready(&task).await {
            tracing::info!(
                task = task_id,
                run = run.id,
                "schedule: run skipped, its provider is not connected"
            );
            self.end_run(run.id, RunStatus::Skipped, RunReason::ProviderUnavailable)
                .await;
            return Err(StartError::Failed(RpcError::new(
                ErrorCode::Unavailable,
                "the task's provider is not connected; the run was skipped",
            )));
        }
        let session = match self.inner.launcher.create(&task).await {
            Ok(session) => session,
            Err(err) => return Err(self.start_failed(run.id, err).await),
        };
        if let Some(live) = self.state().live.get_mut(&run.id) {
            live.session = Some(session.clone());
        }
        let attach = session.clone();
        let run = match self
            .inner
            .store
            .call(move |db| db.attach_schedule_session(run.id, &attach))
            .await
        {
            Ok(run) => run,
            Err(err) => return Err(self.start_failed(run.id, store_error(err)).await),
        };
        if !self.is_live(run.id) {
            // Stopped while its session was made: the prompt is never queued.
            return Ok(run);
        }
        let message = match self
            .inner
            .launcher
            .send(&session, &task.prompt, run.id)
            .await
        {
            Ok(message) => message,
            Err(err) => return Err(self.start_failed(run.id, err).await),
        };
        let live = match self.state().live.get_mut(&run.id) {
            Some(live) => {
                live.message = Some(message);
                true
            }
            None => false,
        };
        if !live {
            // Stopped while the prompt was being queued, when it could not be stopped
            // yet: it must not reach the agent now.
            self.inner.launcher.stop(&session, message).await;
            let id = run.id;
            return Ok(self
                .inner
                .store
                .call(move |db| db.schedule_run(id))
                .await
                .unwrap_or(run));
        }
        self.publish_run(run.clone()).await;
        Ok(run)
    }

    fn is_live(&self, run_id: i64) -> bool {
        self.state().live.contains_key(&run_id)
    }

    async fn start_failed(&self, run_id: i64, err: RpcError) -> StartError {
        // The error may name the folder: only its kind goes to the log.
        tracing::warn!(run = run_id, code = ?err.code, "schedule: a run could not start");
        self.end_run(run_id, RunStatus::Failed, RunReason::StartFailed)
            .await;
        StartError::Failed(err)
    }

    /// Records the end of a run and returns what the engine followed of it, as it was at the
    /// moment it stopped being live: a start still going on may have queued the prompt after
    /// any earlier look. `None` when the run had ended already.
    async fn end_run(&self, run_id: i64, status: RunStatus, reason: RunReason) -> Option<Live> {
        let ended = self.state().live.remove(&run_id);
        let at = self.now_ms();
        match self
            .inner
            .store
            .call(move |db| db.finish_schedule_run(run_id, status, reason, at))
            .await
        {
            Ok(Some(run)) => {
                tracing::info!(
                    run = run_id,
                    status = status.as_str(),
                    reason = reason.as_str(),
                    "schedule: run ended"
                );
                self.publish_run(run).await;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::error!(run = run_id, %err, "schedule: could not record the end of a run")
            }
        }
        ended
    }

    async fn check_budgets(&self, mono: Duration) {
        let over: Vec<(i64, RunReason)> = self
            .state()
            .live
            .iter()
            .filter_map(|(id, live)| {
                let elapsed = mono.saturating_sub(live.started);
                let counters = RunCounters {
                    elapsed: SignedDuration::try_from(elapsed).unwrap_or(SignedDuration::MAX),
                    turns: live.tool_results,
                    limit_share_used: live.subscription.and_then(|(agent, start)| {
                        self.limit_share(agent).map(|now| share_used(start, now))
                    }),
                };
                budget_reason(live.budget.check(&counters)).map(|reason| (*id, reason))
            })
            .collect();
        for (run_id, reason) in over {
            self.stop_run(run_id, reason).await;
        }
    }

    /// Ends the runs whose message the store has as answered while no event ended them:
    /// the follower fell behind the session events and lost those ends. With `at_once`
    /// (right after such a loss) a run ends on the first look; otherwise only on the
    /// second look in a row, a tick later, so an end whose event is still on its way is
    /// recorded as the event tells it.
    async fn end_unheard(&self, at_once: bool) {
        let live: Vec<(i64, SessionId, QueueItemId, RunReason)> = self
            .state()
            .live
            .iter()
            .filter_map(|(id, live)| Some((*id, live.session.clone()?, live.message?, live.reason)))
            .collect();
        for (run_id, session, message, reason) in live {
            let Some(state) = self.inner.launcher.message_state(&session, message).await else {
                continue;
            };
            let ended = match state {
                MessageState::Open(_) => None,
                MessageState::Closed(QueueStatus::Interrupted) => {
                    Some((RunStatus::Interrupted, RunReason::EngineStopped))
                }
                MessageState::Closed(QueueStatus::Cancelled) => {
                    Some((RunStatus::Interrupted, RunReason::UserInterrupted))
                }
                // How the turn ended went with the lost event.
                MessageState::Closed(_) => Some((RunStatus::Done, reason)),
                MessageState::SessionFailed => Some((RunStatus::Failed, RunReason::TurnFailed)),
                MessageState::Gone => Some((RunStatus::Interrupted, RunReason::SessionDeleted)),
            };
            let settled = {
                let mut state = self.state();
                let Some(live) = state.live.get_mut(&run_id) else {
                    continue;
                };
                let seen = std::mem::replace(&mut live.seen_closed, ended.is_some());
                at_once || seen
            };
            if let Some((status, why)) = ended
                && settled
            {
                tracing::warn!(
                    run = run_id,
                    "schedule: a run's end was not heard; ended as the store has it"
                );
                self.end_run(run_id, status, why).await;
            }
        }
    }

    async fn stop_run(&self, run_id: i64, reason: RunReason) {
        tracing::info!(
            run = run_id,
            reason = reason.as_str(),
            "schedule: stopping a run over its budget"
        );
        // Ended first: whatever the session does after this is no longer the run. The
        // message is taken from the entry removed here, not from an earlier look, so a prompt
        // queued in between is stopped too.
        let ended = self.end_run(run_id, RunStatus::Interrupted, reason).await;
        // A prompt not queued yet has nothing to stop: the start withdraws it once it is.
        if let Some(Live {
            session: Some(session),
            message: Some(message),
            ..
        }) = ended
        {
            self.inner.launcher.stop(&session, message).await;
        }
    }

    fn live_of(&self, session: &SessionId) -> Option<(i64, Live)> {
        self.state()
            .live
            .iter()
            .find(|(_, live)| live.session.as_ref() == Some(session))
            .map(|(id, live)| (*id, live.clone()))
    }

    /// What one session event means for the runs.
    pub(crate) async fn on_event(&self, event: &ManagerEvent) {
        match event {
            ManagerEvent::QueueChanged {
                session_id,
                item,
                outcome,
                ..
            } => {
                let Some((run_id, live)) = self.live_of(session_id) else {
                    return;
                };
                // Only the run's own prompt ends it, not a message a person wrote into its
                // session. Until the prompt's id is known (its send has not returned), a
                // message of the run's new session is taken as the prompt.
                if live.message.is_some_and(|message| message != item.id) {
                    return;
                }
                let ended = match (item.status, outcome) {
                    (QueueStatus::Done, Some(TurnOutcome::Completed) | None) => {
                        Some((RunStatus::Done, live.reason))
                    }
                    (QueueStatus::Done, Some(TurnOutcome::Failed)) => {
                        Some((RunStatus::Failed, RunReason::TurnFailed))
                    }
                    (QueueStatus::Done, Some(TurnOutcome::Interrupted)) => {
                        Some((RunStatus::Interrupted, RunReason::UserInterrupted))
                    }
                    (QueueStatus::Interrupted, _) => {
                        Some((RunStatus::Interrupted, RunReason::EngineStopped))
                    }
                    (QueueStatus::Cancelled, _) => {
                        Some((RunStatus::Interrupted, RunReason::UserInterrupted))
                    }
                    _ => None,
                };
                if let Some((status, reason)) = ended {
                    self.end_run(run_id, status, reason).await;
                }
            }
            ManagerEvent::StateChanged {
                session_id,
                state: SessionState::Failed,
                ..
            } => {
                if let Some((run_id, _)) = self.live_of(session_id) {
                    self.end_run(run_id, RunStatus::Failed, RunReason::TurnFailed)
                        .await;
                }
            }
            ManagerEvent::SessionDeleted(session_id) => {
                if let Some((run_id, _)) = self.live_of(session_id) {
                    self.end_run(run_id, RunStatus::Interrupted, RunReason::SessionDeleted)
                        .await;
                }
            }
            ManagerEvent::Agent {
                session_id,
                event:
                    AgentEvent::ToolResult {
                        parent_tool_use_id: None,
                        ..
                    },
            } => {
                let Some((
                    run_id,
                    Live {
                        message: Some(message),
                        ..
                    },
                )) = self.live_of(session_id)
                else {
                    return;
                };
                // A tool result is the run's only while its own prompt is answered: the
                // session may be answering a message a person wrote into it.
                let answering = self.inner.launcher.message_state(session_id, message).await
                    == Some(MessageState::Open(QueueStatus::Sending));
                if !answering {
                    return;
                }
                let over = {
                    let mut state = self.state();
                    let Some(live) = state.live.get_mut(&run_id) else {
                        return;
                    };
                    live.tool_results = live.tool_results.saturating_add(1);
                    let counters = RunCounters {
                        elapsed: SignedDuration::ZERO,
                        turns: live.tool_results,
                        limit_share_used: None,
                    };
                    budget_reason(live.budget.check(&counters))
                };
                if let Some(reason) = over {
                    self.stop_run(run_id, reason).await;
                }
            }
            _ => {}
        }
    }

    // ----- the methods -----

    fn view(&self, task: ScheduledTask, running: bool) -> ScheduleTaskView {
        view_at(task, running, self.inner.clock.wall())
    }

    /// [`Self::view`] with the task's newest run. A store error only leaves the run out.
    async fn view_with_last_run(&self, task: ScheduledTask, running: bool) -> ScheduleTaskView {
        let task_id = task.id;
        let last_run = match self
            .inner
            .store
            .call(move |db| db.latest_schedule_run(task_id))
            .await
        {
            Ok(run) => run,
            Err(err) => {
                tracing::warn!(task = task_id, %err, "schedule: the last run could not be read");
                None
            }
        };
        ScheduleTaskView {
            last_run,
            ..self.view(task, running)
        }
    }

    async fn running_tasks(&self) -> Result<HashSet<i64>, RpcError> {
        self.inner
            .store
            .call(|db| db.running_schedule_runs())
            .await
            .map(|runs| runs.into_iter().map(|run| run.task_id).collect())
            .map_err(store_error)
    }

    fn changed(&self, view: &ScheduleTaskView) {
        (self.inner.publish)(Event::ScheduleChanged {
            task_id: view.task.id,
            task: Some(Box::new(view.clone())),
        });
    }

    /// `schedule.list`.
    pub(crate) async fn list(&self) -> Result<ScheduleTaskList, RpcError> {
        let tasks = self
            .inner
            .store
            .call(|db| db.schedule_tasks())
            .await
            .map_err(store_error)?;
        let running = self.running_tasks().await?;
        let mut latest = self
            .inner
            .store
            .call(|db| db.latest_schedule_runs())
            .await
            .map_err(store_error)?;
        Ok(ScheduleTaskList {
            tasks: tasks
                .into_iter()
                .map(|task| {
                    let busy = running.contains(&task.id);
                    let last_run = latest.remove(&task.id);
                    ScheduleTaskView {
                        last_run,
                        ..self.view(task, busy)
                    }
                })
                .collect(),
            scheduler_enabled: self.inner.settings.enabled,
        })
    }

    /// `schedule.get`.
    pub(crate) async fn get(&self, id: i64) -> Result<ScheduleTaskDetail, RpcError> {
        let (task, runs, running) = self
            .inner
            .store
            .call(move |db| {
                let task = db.schedule_task(id)?;
                let runs = db.schedule_runs(&RunFilter {
                    task_id: Some(id),
                    before: None,
                    limit: navak_ipc::SCHEDULE_GET_RUNS as usize,
                })?;
                let running = db
                    .running_schedule_runs()?
                    .iter()
                    .any(|run| run.task_id == id);
                Ok((task, runs.runs, running))
            })
            .await
            .map_err(store_error)?;
        Ok(ScheduleTaskDetail {
            task: ScheduleTaskView {
                // Newest first: the first is the last run.
                last_run: runs.first().cloned(),
                ..self.view(task, running)
            },
            runs,
        })
    }

    /// `schedule.save`.
    pub(crate) async fn save(&self, draft: TaskDraft) -> Result<ScheduleTaskView, RpcError> {
        check_draft(&draft)?;
        let now = self.now_ms();
        let task = self
            .inner
            .store
            .call(move |db| db.save_schedule_task(&draft, None, now))
            .await
            .map_err(store_error)?;
        tracing::info!(
            task = task.id,
            enabled = task.enabled,
            "schedule: task saved"
        );
        let running = self.running_tasks().await?.contains(&task.id);
        let view = self.view_with_last_run(task, running).await;
        self.changed(&view);
        Ok(view)
    }

    /// `schedule.delete`.
    pub(crate) async fn delete(&self, id: i64) -> Result<(), RpcError> {
        self.inner
            .store
            .call(move |db| db.delete_schedule_task(id))
            .await
            .map_err(store_error)?;
        tracing::info!(task = id, "schedule: task deleted");
        (self.inner.publish)(Event::ScheduleChanged {
            task_id: id,
            task: None,
        });
        Ok(())
    }

    /// `schedule.set_enabled`.
    pub(crate) async fn set_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<ScheduleTaskView, RpcError> {
        let before = self
            .inner
            .store
            .call(move |db| db.schedule_task(id))
            .await
            .map_err(store_error)?;
        if enabled {
            check_cwd(before.cwd.as_deref(), true)?;
            if let Some(cron) = &before.cron {
                Schedule::parse(cron, &before.time_zone)
                    .map_err(|err| RpcError::bad_request(err.to_string()))?;
            }
        }
        let now = self.now_ms();
        let task = self
            .inner
            .store
            .call(move |db| db.set_schedule_enabled(id, enabled, now))
            .await
            .map_err(store_error)?;
        tracing::info!(task = id, enabled, "schedule: task switched");
        let running = self.running_tasks().await?.contains(&id);
        let view = self.view_with_last_run(task, running).await;
        self.changed(&view);
        Ok(view)
    }

    /// `schedule.run_now`: a run whose start time is now, whether the task is on or not.
    pub(crate) async fn run_now(&self, id: i64) -> Result<ScheduleRun, RpcError> {
        let task = self
            .inner
            .store
            .call(move |db| db.local_schedule_task(id))
            .await
            .map_err(store_error)?;
        check_cwd(task.cwd.as_deref(), true)?;
        let slot = self.now_ms();
        self.start(task, None, slot, RunReason::Manual)
            .await
            .map_err(|err| match err {
                StartError::Busy => store_error(navak_store::Error::ScheduleTaskBusy(id)),
                StartError::Handled => RpcError::new(
                    ErrorCode::Conflict,
                    "a run of this task was started at this very moment",
                ),
                StartError::Failed(err) => err,
                StartError::Claim(err) => store_error(err),
            })
    }

    /// `schedule.runs`.
    pub(crate) async fn runs(&self, query: ScheduleRunsQuery) -> Result<ScheduleRunPage, RpcError> {
        let limit = query
            .limit
            .unwrap_or(navak_ipc::DEFAULT_SCHEDULE_RUNS_LIMIT)
            .clamp(1, navak_ipc::MAX_SCHEDULE_RUNS_LIMIT) as usize;
        let filter = RunFilter {
            task_id: query.task_id,
            before: query.before,
            limit,
        };
        let rows = self
            .inner
            .store
            .call(move |db| db.schedule_runs(&filter))
            .await
            .map_err(store_error)?;
        Ok(ScheduleRunPage {
            runs: rows.runs,
            next_before: rows.next_before,
        })
    }

    fn import_sources(&self) -> (PathBuf, Vec<PathBuf>) {
        let paths = &self.inner.settings.import;
        let claude_dir = paths.claude_dir.clone().unwrap_or_else(|| {
            let home = std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .or_else(std::env::home_dir)
                .unwrap_or_default();
            import::claude_config_dir(std::env::var_os("CLAUDE_CONFIG_DIR").as_deref(), &home)
        });
        let desktop = paths.desktop_dirs.clone().unwrap_or_else(|| {
            let app_data = std::env::var_os("APPDATA").map(PathBuf::from);
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            import::desktop_data_dirs(app_data.as_deref(), local.as_deref())
        });
        (claude_dir, desktop)
    }

    async fn read_import(
        &self,
        folders: Vec<String>,
    ) -> Result<(import::ImportReport, String), RpcError> {
        let (claude_dir, desktop) = self.import_sources();
        let time_zone = local_time_zone();
        let zone = time_zone.clone();
        let report = tokio::task::spawn_blocking(move || {
            let report = import::read_selected_candidates(
                &ImportSources {
                    config_dir: &claude_dir,
                    desktop_data_dirs: &desktop,
                    time_zone: &zone,
                },
                &folders,
            )
            .map_err(|err| RpcError::new(ErrorCode::Unavailable, err.to_string()))?;
            check_import_reply_budget(&report, &folders, &zone)?;
            Ok::<_, RpcError>(report)
        })
        .await
        .map_err(|err| RpcError::internal(err.to_string()))??;
        Ok((report, time_zone))
    }

    async fn import_keys(&self) -> Result<Vec<import::ImportKey>, RpcError> {
        let keys = self
            .inner
            .store
            .call(|db| db.schedule_import_keys())
            .await
            .map_err(store_error)?;
        Ok(keys
            .into_iter()
            .map(|k| import::ImportKey {
                name: k.name,
                prompt_sha256: k.prompt_sha256,
            })
            .collect())
    }

    /// `schedule.import_preview`.
    pub(crate) async fn import_preview(
        &self,
        folders: Vec<String>,
    ) -> Result<ScheduleImportPreview, RpcError> {
        let (report, time_zone) = self.read_import(folders).await?;
        let existing = self.import_keys().await?;
        let actions = import::plan_import(&report.candidates, &existing);
        let candidates = report
            .candidates
            .iter()
            .zip(&actions)
            .map(|(c, action)| ImportCandidateView {
                folder: c.folder.clone(),
                name: c.name.clone(),
                description: c.description.clone(),
                prompt: c.prompt.clone(),
                cron: c.schedule.as_ref().map(|s| s.expression().to_owned()),
                cwd: c.cwd.as_ref().map(|p| p.display().to_string()),
                enabled_in_desktop: c.enabled,
                notes: c.notes.iter().map(|n| note_name(*n).to_owned()).collect(),
                needs_manual_setup: c.needs_manual_setup(),
                already_imported: matches!(action, ImportAction::AlreadyImported { .. }),
            })
            .collect();
        Ok(ScheduleImportPreview {
            candidates,
            skipped: report
                .skipped
                .iter()
                .map(|s| ImportSkippedView {
                    folder: s.folder.clone(),
                    reason: skip_name(s.reason).to_owned(),
                })
                .collect(),
            over_limit: u32::try_from(report.over_limit).unwrap_or(u32::MAX),
            schedule_source: match report.schedule_source {
                ScheduleSource::NotFound => ImportScheduleSource::NotFound,
                ScheduleSource::Undocumented { .. } => ImportScheduleSource::Undocumented,
                _ => ImportScheduleSource::Other,
            },
            time_zone,
        })
    }

    /// `schedule.import`: every imported task comes in switched off.
    pub(crate) async fn import(
        &self,
        mut request: ImportSchedule,
    ) -> Result<ScheduleImported, RpcError> {
        request.folders.sort_unstable();
        request.folders.dedup();
        let (report, time_zone) = self.read_import(request.folders.clone()).await?;
        let existing = self.import_keys().await?;
        let wanted = report.candidates;
        // The reader did not inspect the sorted tail beyond the selection limit.
        let over_limit = request
            .folders
            .split_off(request.folders.len().saturating_sub(report.over_limit));
        let mut result = ScheduleImported {
            not_found: request
                .folders
                .iter()
                .filter(|f| !wanted.iter().any(|c| &c.folder == *f))
                .cloned()
                .collect(),
            ..ScheduleImported::default()
        };
        for (candidate, action) in wanted.iter().zip(import::plan_import(&wanted, &existing)) {
            let new = match action {
                ImportAction::Create(new) => new,
                ImportAction::AlreadyImported { folder, .. } => {
                    result.already_imported.push(folder);
                    continue;
                }
            };
            let draft = TaskDraft {
                provider: None,
                id: None,
                name: new.name.clone(),
                description: new.description.clone(),
                prompt: new.prompt.clone(),
                cron: new.schedule.as_ref().map(|s| s.expression().to_owned()),
                time_zone: new
                    .schedule
                    .as_ref()
                    .map_or_else(|| time_zone.clone(), |s| s.time_zone().to_owned()),
                cwd: new.cwd.as_ref().map(|p| p.display().to_string()),
                agent: navak_core::model::AgentKind::Claude,
                model: None,
                permission_mode: None,
                // Switched on only by the owner, after a look at it.
                enabled: false,
                max_run_secs: None,
                max_turns: None,
                catch_up_days: Some(DEFAULT_CATCH_UP_DAYS),
            };
            let key = ImportKey {
                name: new.key.name.clone(),
                prompt_sha256: new.key.prompt_sha256.clone(),
            };
            let now = self.now_ms();
            match self
                .inner
                .store
                .call(move |db| db.save_schedule_task(&draft, Some(&key), now))
                .await
            {
                Ok(task) => {
                    let view = self.view(task, false);
                    self.changed(&view);
                    result.created.push(view);
                }
                Err(navak_store::Error::ScheduleAlreadyImported) => {
                    result.already_imported.push(candidate.folder.clone());
                }
                Err(err) => {
                    tracing::warn!(%err, "schedule: an imported task was refused");
                    result.refused.push(candidate.folder.clone());
                }
            }
        }
        result.refused.extend(over_limit);
        tracing::info!(
            created = result.created.len(),
            already = result.already_imported.len(),
            refused = result.refused.len(),
            "schedule: tasks imported from Claude Desktop"
        );
        Ok(result)
    }
}

/// Account for the variable text in either import reply before the first write.
/// The same selection must fit both preview and confirmation. A created task
/// repeats its name in its import key and carries both schedule descriptions.
fn check_import_reply_budget(
    report: &import::ImportReport,
    folders: &[String],
    zone: &str,
) -> Result<(), RpcError> {
    // Reserve space for the envelope and for each row's fixed JSON fields
    // (including notes, IDs, timestamps and the import hash).
    const ROW_OVERHEAD: usize = 1024;
    let mut bytes = ROW_OVERHEAD * (1 + report.candidates.len() + report.skipped.len());
    // Unknown, skipped, duplicate and over-limit task IDs can appear in a reply.
    let ids: std::collections::BTreeSet<_> = folders.iter().collect();
    bytes += serde_json::to_vec(&ids)
        .map_err(|e| RpcError::internal(e.to_string()))?
        .len();
    for c in &report.candidates {
        let schedule = c
            .schedule
            .as_ref()
            .map(|s| (s.expression(), s.describe(Lang::Ru), s.describe(Lang::En)));
        let text = (
            &c.folder,
            &c.name,
            &c.name,
            &c.description,
            &c.prompt,
            schedule,
            c.cwd.as_ref().map(|p| p.to_string_lossy()),
            zone,
        );
        bytes += serde_json::to_vec(&text)
            .map_err(|e| RpcError::internal(e.to_string()))?
            .len();
    }
    if bytes > navak_ipc::DEFAULT_MAX_FRAME_BYTES {
        return Err(RpcError::bad_request(
            "import selection is too large for one response; select fewer folders",
        ));
    }
    Ok(())
}

/// Why a run did not start.
#[derive(Debug)]
enum StartError {
    /// The start could not be claimed using the observed task.
    Claim(navak_store::Error),
    /// Another run of the task goes.
    Busy,
    /// The start time already has a run row.
    Handled,
    /// The session could not be created or the prompt not sent; the run is recorded
    /// as failed.
    Failed(RpcError),
}

/// The planner's settings for a task's catch-up window; never shorter than the grace
/// that counts a start as on time, so a tick a little late is not a missed start.
fn plan_config(catch_up_days: u32) -> PlanConfig {
    let default = PlanConfig::default();
    let window = SignedDuration::from_hours(i64::from(catch_up_days) * 24);
    PlanConfig {
        catch_up_window: window.max(default.on_time_grace),
        ..default
    }
}

/// Percentage points of the five-hour limit a run used: from its share at the start to the
/// share now. A share lower than at the start means the window reset meanwhile: what the
/// run used of the old window is lost, the new window's share is counted.
fn share_used(start: f64, now: f64) -> f64 {
    let used = if now >= start { now - start } else { now };
    used * 100.0
}

fn budget_reason(verdict: BudgetVerdict) -> Option<RunReason> {
    match verdict {
        BudgetVerdict::Continue => None,
        BudgetVerdict::Stop(navak_schedule::BudgetExceeded::Duration { .. }) => {
            Some(RunReason::TimeBudget)
        }
        BudgetVerdict::Stop(navak_schedule::BudgetExceeded::Turns { .. }) => {
            Some(RunReason::TurnBudget)
        }
        BudgetVerdict::Stop(navak_schedule::BudgetExceeded::LimitShare { .. }) => {
            Some(RunReason::LimitBudget)
        }
    }
}

/// A task as the protocol shows it, at `now`.
fn view_at(task: ScheduledTask, running: bool, now: navak_schedule::Timestamp) -> ScheduleTaskView {
    let parsed = task
        .cron
        .as_deref()
        .map(|cron| Schedule::parse(cron, &task.time_zone));
    let (when, next_run_at, problem) = match parsed {
        None => (None, None, None),
        Some(Err(err)) => (None, None, Some(err.to_string())),
        Some(Ok(schedule)) => (
            Some(ScheduleWhen {
                ru: schedule.describe(Lang::Ru),
                en: schedule.describe(Lang::En),
            }),
            task.enabled
                .then(|| schedule.next_after(now))
                .flatten()
                .map(|t| t.as_millisecond()),
            None,
        ),
    };
    ScheduleTaskView {
        task,
        when,
        next_run_at,
        running,
        problem,
        last_run: None,
    }
}

fn check_cwd(cwd: Option<&str>, must_exist: bool) -> Result<(), RpcError> {
    let Some(cwd) = cwd else {
        return Err(RpcError::bad_request("the task has no folder"));
    };
    let path = Path::new(cwd);
    if !path.is_absolute() {
        return Err(RpcError::bad_request(
            "the task's folder must be an absolute path",
        ));
    }
    if must_exist && !path.is_dir() {
        return Err(RpcError::bad_request("the task's folder does not exist"));
    }
    Ok(())
}

/// What `schedule.save` checks beyond the store's limits: the schedule, the time zone,
/// the folder and the permission mode.
fn check_draft(draft: &TaskDraft) -> Result<(), RpcError> {
    draft
        .check()
        .map_err(|limit| RpcError::bad_request(limit.to_string()))?;
    match &draft.cron {
        Some(cron) => {
            Schedule::parse(cron, &draft.time_zone)
                .map_err(|err| RpcError::bad_request(err.to_string()))?;
        }
        None => {
            jiff::tz::TimeZone::get(&draft.time_zone).map_err(|_| {
                RpcError::bad_request(format!("unknown time zone `{}`", draft.time_zone))
            })?;
        }
    }
    if draft.cwd.is_some() {
        check_cwd(draft.cwd.as_deref(), draft.enabled)?;
    }
    if draft.agent == navak_core::model::AgentKind::Codex {
        navak_agents::codex::Preset::parse(draft.permission_mode.as_deref())
            .map_err(|err| RpcError::bad_request(err.to_string()))?;
    }
    Ok(())
}

/// This computer's IANA time zone, or `UTC` when it has no name.
fn local_time_zone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

fn note_name(note: Note) -> &'static str {
    match note {
        Note::NoHeader => "no_header",
        Note::UnclosedHeader => "unclosed_header",
        Note::BrokenHeaderLines => "broken_header_lines",
        Note::NameFromFolder => "name_from_folder",
        Note::EmptyPrompt => "empty_prompt",
        Note::LossyText => "lossy_text",
        Note::UndocumentedSource => "undocumented_source",
        Note::ScheduleNotFound => "schedule_not_found",
        Note::ScheduleUnreadable => "schedule_unreadable",
        Note::ScheduleInvalid => "schedule_invalid",
        Note::ScheduleAmbiguous => "schedule_ambiguous",
        Note::CwdNotFound => "cwd_not_found",
        Note::EnabledUnknown => "enabled_unknown",
        _ => "other",
    }
}

fn skip_name(reason: import::SkipReason) -> &'static str {
    match reason {
        import::SkipReason::Link => "link",
        import::SkipReason::NoTaskFile => "no_task_file",
        import::SkipReason::TooLarge { .. } => "too_large",
        import::SkipReason::NotText => "not_text",
        import::SkipReason::BadName => "bad_name",
        import::SkipReason::Unreadable => "unreadable",
        _ => "other",
    }
}
